//! The simulated device on this computer's real Bluetooth radio.
//!
//! The services come from the device file, so the radio offers exactly what
//! the file says. Three things the operating systems' Bluetooth interfaces
//! don't pass on, so a real device behaves differently here:
//! - the MTU, taken to be the device's largest;
//! - most error codes: a refusal arrives as "unlikely error";
//! - pairing: the simulator decides for itself who is bonded.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use ble_peripheral_rust::gatt::characteristic::Characteristic as RadioCharacteristic;
use ble_peripheral_rust::gatt::peripheral_event::{
    PeripheralEvent, ReadRequestResponse, RequestResponse, WriteRequestResponse,
};
use ble_peripheral_rust::gatt::properties::{AttributePermission, CharacteristicProperty};
use ble_peripheral_rust::gatt::service::Service;
use ble_peripheral_rust::{Peripheral, PeripheralImpl};
use gestura_device::{AttError, Characteristic, DeviceProfile};
use tokio::sync::mpsc;
use uuid::Uuid;

use super::haptic::MAX_COMMAND;
use super::host::{Notification, SimHost};
use super::{Central, SimDevice};

/// Puts the device on the air and returns the name it goes by. It stays there
/// until the program ends.
pub async fn advertise(host: SimHost) -> Result<String> {
    let profile = host.with(|device| device.profile().clone());
    // Hosts tell a simulator from a ring by this word.
    let name = format!("{} Simulator", profile.name);
    let (events, incoming) = mpsc::channel(256);
    let mut radio = Peripheral::new(events)
        .await
        .map_err(|e| anyhow!("{e}"))
        .context("this computer has no Bluetooth to use")?;
    wait_for_power(&mut radio).await?;
    let [own, information] = services(&profile);
    radio
        .add_service(&own)
        .await
        .map_err(|e| anyhow!("{e}"))
        .context("the system refused the device's service")?;
    // macOS keeps this service to itself. Hosts then go by the name.
    if let Err(e) = radio.add_service(&information).await {
        tracing::warn!("Not offering the device information service: {e}");
    }
    radio
        .start_advertising(&name, &[own.uuid])
        .await
        .map_err(|e| anyhow!("{e}"))
        .context("the system refused to advertise")?;
    tokio::spawn(run(radio, host, incoming));
    Ok(name)
}

async fn wait_for_power(radio: &mut Peripheral) -> Result<()> {
    for _ in 0..50 {
        if radio.is_powered().await.map_err(|e| anyhow!("{e}"))? {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    bail!("Bluetooth is switched off")
}

/// The device's own service, and the standard one that names it.
fn services(profile: &DeviceProfile) -> [Service; 2] {
    let [own, information] = [Characteristic::GestureEvent, Characteristic::Model].map(|c| {
        let service = c.service();
        Service {
            uuid: service,
            primary: true,
            characteristics: Characteristic::ALL
                .into_iter()
                .filter(|c| c.service() == service && c.present_on(profile))
                .map(characteristic)
                .collect(),
        }
    });
    [own, information]
}

fn characteristic(c: Characteristic) -> RadioCharacteristic {
    let has = c.properties();
    let mut properties = Vec::new();
    let mut permissions = Vec::new();
    if has.read {
        properties.push(CharacteristicProperty::Read);
        permissions.push(AttributePermission::Readable);
    }
    if has.write {
        properties.push(CharacteristicProperty::Write);
        permissions.push(AttributePermission::Writeable);
    }
    if has.notify {
        properties.push(CharacteristicProperty::Notify);
    }
    if has.indicate {
        properties.push(CharacteristicProperty::Indicate);
    }
    RadioCharacteristic {
        uuid: c.uuid(),
        properties,
        permissions,
        value: None,
        descriptors: vec![],
    }
}

/// One host on the radio.
struct Client {
    central: Central,
    listening: usize,
    /// A long write, as far as it has arrived.
    partial: Vec<u8>,
}

struct Radio {
    host: SimHost,
    clients: BTreeMap<String, Client>,
    outgoing: mpsc::UnboundedSender<Notification>,
}

async fn run(mut radio: Peripheral, host: SimHost, mut incoming: mpsc::Receiver<PeripheralEvent>) {
    let (outgoing, mut notifications) = mpsc::unbounded_channel();
    let mut state = Radio {
        host,
        clients: BTreeMap::new(),
        outgoing,
    };
    loop {
        tokio::select! {
            event = incoming.recv() => match event {
                Some(event) => state.on(event),
                None => return,
            },
            Some(Some((characteristic, bytes))) = notifications.recv() => {
                if let Err(e) = radio.update_characteristic(characteristic.uuid(), bytes).await {
                    tracing::warn!("A notification didn't go out: {e}");
                }
            }
        }
    }
}

impl Radio {
    fn on(&mut self, event: PeripheralEvent) {
        match event {
            PeripheralEvent::StateUpdate { is_powered } => {
                tracing::info!("Bluetooth is {}", if is_powered { "on" } else { "off" });
            }
            PeripheralEvent::CharacteristicSubscriptionUpdate {
                request,
                subscribed,
            } => {
                let result = self.act(
                    &request.client,
                    request.characteristic,
                    |device, client, c| {
                        if subscribed {
                            device.subscribe(client.central, c)?;
                            client.listening += 1;
                        } else {
                            device.unsubscribe(client.central, c);
                            client.listening = client.listening.saturating_sub(1);
                        }
                        Ok(())
                    },
                );
                if let Err(e) = result {
                    tracing::warn!("Subscription refused: {e}");
                }
                // The only sign the radio gives that a host left.
                if !subscribed
                    && self
                        .clients
                        .get(&request.client)
                        .is_some_and(|c| c.listening == 0)
                {
                    self.drop_client(&request.client);
                }
            }
            PeripheralEvent::ReadRequest {
                request,
                offset,
                responder,
            } => {
                let result = self
                    .act(
                        &request.client,
                        request.characteristic,
                        |device, client, c| device.read(client.central, c),
                    )
                    .and_then(|value| {
                        value
                            .get(offset as usize..)
                            .map(<[u8]>::to_vec)
                            .ok_or(AttError::InvalidOffset)
                    });
                let (value, response) = match result {
                    Ok(value) => (value, RequestResponse::Success),
                    Err(e) => (Vec::new(), code(e)),
                };
                // The system gave up waiting; nobody to tell.
                let _ = responder.send(ReadRequestResponse { value, response });
            }
            PeripheralEvent::WriteRequest {
                request,
                value,
                offset,
                responder,
            } => {
                let result = self.act(
                    &request.client,
                    request.characteristic,
                    |device, client, c| write_piece(device, client, c, offset as usize, &value),
                );
                let response = result.map_or_else(code, |()| RequestResponse::Success);
                let _ = responder.send(WriteRequestResponse { response });
            }
        }
    }

    fn act<R>(
        &mut self,
        name: &str,
        uuid: Uuid,
        act: impl FnOnce(&mut SimDevice, &mut Client, Characteristic) -> Result<R, AttError>,
    ) -> Result<R, AttError> {
        let characteristic = Characteristic::from_uuid(uuid).ok_or(AttError::AttributeNotFound)?;
        // The device may have dropped this host, by going flat for one.
        let gone = self
            .clients
            .get(name)
            .is_some_and(|client| self.host.with(|d| d.mtu(client.central).is_none()));
        if gone {
            self.clients.remove(name);
        }
        if !self.clients.contains_key(name) {
            self.connect(name)?;
        }
        let client = self
            .clients
            .get_mut(name)
            .ok_or(AttError::RequestNotSupported)?;
        self.host.with(|device| act(device, client, characteristic))
    }

    fn connect(&mut self, name: &str) -> Result<(), AttError> {
        let quiet: Vec<_> = self
            .clients
            .iter()
            .filter(|(_, c)| c.listening == 0)
            .map(|(name, _)| name.clone())
            .collect();
        // A host that only read something and left never said goodbye.
        quiet.iter().for_each(|name| self.drop_client(name));
        let (central, mut feed) = self.host.attach(u16::MAX).map_err(|e| {
            tracing::warn!("A host was turned away: {e}");
            AttError::RequestNotSupported
        })?;
        let outgoing = self.outgoing.clone();
        tokio::spawn(async move {
            while let Some(Some(notification)) = feed.recv().await {
                if outgoing.send(Some(notification)).is_err() {
                    return;
                }
            }
        });
        self.clients.insert(
            name.into(),
            Client {
                central,
                listening: 0,
                partial: Vec::new(),
            },
        );
        Ok(())
    }

    fn drop_client(&mut self, name: &str) {
        if let Some(client) = self.clients.remove(name) {
            self.host.with(|device| device.disconnect(client.central));
        }
    }
}

/// The radio hands over the pieces of a long write but not its end, so a
/// command counts as whole when its JSON is, as on the ring.
fn write_piece(
    device: &mut SimDevice,
    client: &mut Client,
    characteristic: Characteristic,
    offset: usize,
    piece: &[u8],
) -> Result<(), AttError> {
    if offset == 0 {
        client.partial.clear();
    }
    if offset != client.partial.len() || offset + piece.len() > MAX_COMMAND {
        client.partial.clear();
        return Err(AttError::InvalidOffset);
    }
    client.partial.extend_from_slice(piece);
    let waiting = characteristic == Characteristic::HapticCommand
        && serde_json::from_slice::<serde::de::IgnoredAny>(&client.partial)
            .is_err_and(|e| e.is_eof());
    if waiting {
        return Ok(());
    }
    let whole = std::mem::take(&mut client.partial);
    super::host::write_any_length(device, client.central, characteristic, &whole)
}

fn code(error: AttError) -> RequestResponse {
    match error {
        AttError::InvalidOffset => RequestResponse::InvalidOffset,
        AttError::RequestNotSupported => RequestResponse::RequestNotSupported,
        AttError::AttributeNotFound => RequestResponse::InvalidHandle,
        _ => RequestResponse::UnlikelyError,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gestura_device::ProfileRegistry;

    #[test]
    fn the_radio_offers_what_the_file_says() {
        let registry = ProfileRegistry::builtin();
        let offered = |id: &str| {
            let [own, _] = services(registry.get(id).expect("built in"));
            own.characteristics
                .iter()
                .filter_map(|c| Characteristic::from_uuid(c.uuid))
                .collect::<Vec<_>>()
        };
        let ring = offered("gestura.b1");
        assert!(
            ring.contains(&Characteristic::Config) && ring.contains(&Characteristic::RawStream)
        );
        assert!(!ring.contains(&Characteristic::Descriptor));
        let dial = offered("example.desk_dial");
        assert!(dial.contains(&Characteristic::Descriptor));
        assert!(!dial.contains(&Characteristic::BatteryLevel));
    }

    #[test]
    fn a_command_in_pieces_plays_once() {
        let mut device = SimDevice::new(
            ProfileRegistry::builtin()
                .get("gestura.b1")
                .unwrap()
                .clone(),
        );
        let mut client = Client {
            central: device.connect(u16::MAX).unwrap(),
            listening: 0,
            partial: Vec::new(),
        };
        let command = br#"{"sequence":3,"payload":{"pattern":{"pattern_kind":"tick"}}}"#;
        let mut write = |device: &mut SimDevice, offset, piece: &[u8]| {
            write_piece(
                device,
                &mut client,
                Characteristic::HapticCommand,
                offset,
                piece,
            )
        };
        // An abandoned write leaves nothing behind.
        write(&mut device, 0, &command[..10]).unwrap();
        write(&mut device, 0, &command[..20]).unwrap();
        assert_eq!(
            write(&mut device, 25, &command[25..]),
            Err(AttError::InvalidOffset)
        );
        write(&mut device, 0, &command[..20]).unwrap();
        write(&mut device, 20, &command[20..]).unwrap();
        let buzzes = device
            .drain()
            .events
            .into_iter()
            .filter(|e| matches!(e, super::super::SimEvent::Haptic { .. }))
            .count();
        assert_eq!(buzzes, 1);
    }
}
