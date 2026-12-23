//! A simulated device running in real time, and a connection to it.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use gestura_device::{AttError, Characteristic, DeviceLink, LinkError, MAX_VALUE, NotifyFn};
use tokio::sync::{broadcast, mpsc};

use super::{Central, ConnectError, SimDevice, SimEvent};

const TICK: Duration = Duration::from_millis(10);

/// What a connection hears: a notification, or `None` when it is over.
pub type Notification = Option<(Characteristic, Vec<u8>)>;

struct Inner {
    device: SimDevice,
    listeners: BTreeMap<Central, mpsc::UnboundedSender<Notification>>,
}

/// Shared handle to a running device. Clones point at the same one; the
/// device stops with the last of them.
#[derive(Clone)]
pub struct SimHost {
    inner: Arc<Mutex<Inner>>,
    events: broadcast::Sender<SimEvent>,
}

impl SimHost {
    /// Starts the clock. Must be called inside a tokio runtime.
    pub fn start(device: SimDevice) -> Self {
        let host = Self {
            inner: Arc::new(Mutex::new(Inner {
                device,
                listeners: BTreeMap::new(),
            })),
            events: broadcast::channel(256).0,
        };
        tokio::spawn(run_clock(Arc::downgrade(&host.inner), host.events.clone()));
        host
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // A panic elsewhere doesn't make the device's own state wrong.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Does something with the device and delivers what comes of it.
    pub fn with<R>(&self, act: impl FnOnce(&mut SimDevice) -> R) -> R {
        let mut inner = self.lock();
        let result = act(&mut inner.device);
        deliver(&mut inner, &self.events);
        result
    }

    /// Replaces the device, as if the old one was switched off.
    pub fn replace(&self, build: impl FnOnce() -> SimDevice) {
        let mut inner = self.lock();
        for central in inner.device.centrals().map(|(c, _)| c).collect::<Vec<_>>() {
            inner.device.disconnect(central);
        }
        deliver(&mut inner, &self.events);
        // The firmware engine can only be used once at a time, so the old
        // device has to go before the new one is built.
        let parked = SimDevice::new(inner.device.profile().clone());
        drop(std::mem::replace(&mut inner.device, parked));
        inner.device = build();
    }

    pub fn events(&self) -> broadcast::Receiver<SimEvent> {
        self.events.subscribe()
    }

    /// Connects, as a Bluetooth host would, and returns the raw notification
    /// feed with the connection's number.
    pub fn attach(
        &self,
        mtu: u16,
    ) -> Result<(Central, mpsc::UnboundedReceiver<Notification>), ConnectError> {
        let mut inner = self.lock();
        let central = inner.device.connect(mtu)?;
        let (tx, rx) = mpsc::unbounded_channel();
        inner.listeners.insert(central, tx);
        deliver(&mut inner, &self.events);
        Ok((central, rx))
    }

    /// Opens a [`DeviceLink`], at the largest MTU the device takes.
    pub fn link(&self) -> Result<SimLink, ConnectError> {
        self.link_with_mtu(u16::MAX)
    }

    pub fn link_with_mtu(&self, mtu: u16) -> Result<SimLink, ConnectError> {
        let (central, mut feed) = self.attach(mtu)?;
        let handlers: Arc<Mutex<BTreeMap<Characteristic, NotifyFn>>> = Arc::default();
        let calls = handlers.clone();
        tokio::spawn(async move {
            while let Some(Some((characteristic, bytes))) = feed.recv().await {
                let handler = calls
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&characteristic)
                    .cloned();
                if let Some(handler) = handler {
                    handler(&bytes);
                }
            }
        });
        Ok(SimLink {
            host: self.clone(),
            central,
            handlers,
        })
    }
}

async fn run_clock(inner: Weak<Mutex<Inner>>, events: broadcast::Sender<SimEvent>) {
    let mut last = Instant::now();
    let mut timer = tokio::time::interval(TICK);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        timer.tick().await;
        let Some(inner) = inner.upgrade() else {
            return;
        };
        let elapsed = last.elapsed().as_millis() as u64;
        last += Duration::from_millis(elapsed);
        let mut inner = inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.device.advance(elapsed);
        deliver(&mut inner, &events);
    }
}

fn deliver(inner: &mut Inner, events: &broadcast::Sender<SimEvent>) {
    let output = inner.device.drain();
    for (central, characteristic, bytes) in output.notifications {
        if let Some(listener) = inner.listeners.get(&central) {
            // A closed feed is a host that is going away.
            let _ = listener.send(Some((characteristic, bytes)));
        }
    }
    for event in output.events {
        if let SimEvent::Disconnected { central } = event
            && let Some(listener) = inner.listeners.remove(&central)
        {
            let _ = listener.send(None);
        }
        // Nobody watching is fine.
        let _ = events.send(event);
    }
}

/// A connection to a [`SimHost`], through the same interface as Bluetooth.
/// Dropping it disconnects.
pub struct SimLink {
    host: SimHost,
    central: Central,
    handlers: Arc<Mutex<BTreeMap<Characteristic, NotifyFn>>>,
}

impl SimLink {
    fn handlers(&self) -> MutexGuard<'_, BTreeMap<Characteristic, NotifyFn>> {
        self.handlers.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// For tests that play both sides.
    pub fn central(&self) -> Central {
        self.central
    }

    fn request<R>(
        &self,
        act: impl FnOnce(&mut SimDevice, Central) -> Result<R, AttError>,
    ) -> Result<R, LinkError> {
        self.host.with(|device| {
            if device.mtu(self.central).is_none() {
                return Err(LinkError::Disconnected);
            }
            act(device, self.central).map_err(LinkError::from)
        })
    }
}

/// One write the way an operating system does it: whole if it fits, otherwise
/// as a long write, which ends at 512 bytes.
pub fn write_any_length(
    device: &mut SimDevice,
    central: Central,
    characteristic: Characteristic,
    bytes: &[u8],
) -> Result<(), AttError> {
    let mtu = usize::from(device.mtu(central).ok_or(AttError::AttributeNotFound)?);
    if bytes.len() <= mtu - 3 {
        return device.write(central, characteristic, bytes);
    }
    let mut offset = 0;
    for piece in bytes.chunks(mtu - 5) {
        device.prepare_write(central, characteristic, offset, piece)?;
        offset += piece.len();
    }
    device.execute_write(central)
}

#[async_trait]
impl DeviceLink for SimLink {
    fn has(&self, characteristic: Characteristic) -> bool {
        self.host.with(|device| device.has(characteristic))
    }

    async fn read(&self, characteristic: Characteristic) -> Result<Vec<u8>, LinkError> {
        self.request(|device, central| device.read(central, characteristic))
    }

    fn max_write(&self) -> usize {
        let mtu = self.host.with(|device| device.mtu(self.central));
        usize::from(mtu.unwrap_or(23) - 3).min(MAX_VALUE)
    }

    async fn write(&self, characteristic: Characteristic, bytes: &[u8]) -> Result<(), LinkError> {
        self.request(|device, central| write_any_length(device, central, characteristic, bytes))
    }

    async fn subscribe(
        &self,
        characteristic: Characteristic,
        on_notify: NotifyFn,
    ) -> Result<(), LinkError> {
        // First, so nothing sent straight after subscribing is lost.
        self.handlers().insert(characteristic, on_notify);
        self.request(|device, central| device.subscribe(central, characteristic))
            .inspect_err(|_| {
                self.handlers().remove(&characteristic);
            })
    }

    async fn unsubscribe(&self, characteristic: Characteristic) -> Result<(), LinkError> {
        self.request(|device, central| {
            device.unsubscribe(central, characteristic);
            Ok(())
        })?;
        self.handlers().remove(&characteristic);
        Ok(())
    }

    async fn disconnect(&self) {
        self.host.with(|device| device.disconnect(self.central));
    }
}

impl Drop for SimLink {
    fn drop(&mut self) {
        self.host.with(|device| device.disconnect(self.central));
    }
}
