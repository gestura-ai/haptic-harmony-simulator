//! Runs a simulated Gestura device: in a window, in the terminal, or headless
//! for other programs to connect to.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::{Parser, ValueEnum};
use crossterm::event::{Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal;
use futures_util::StreamExt;
use gestura_device::{Gesture, ProfileRegistry};
use haptic_harmony_simulation::device::control::{DeviceSource, Request, Simulator};
use haptic_harmony_simulation::device::power::Charger;
use haptic_harmony_simulation::device::{Pairing, Policy, SimEvent, server};
use tokio::sync::broadcast::error::RecvError;

/// Simulates Gestura hardware, from a device file.
#[derive(Parser, Debug)]
#[command(name = "gestura-ring-sim", version)]
struct Args {
    /// Device file, or a built-in device (see --list-devices)
    #[arg(short, long, default_value = "b1", visible_alias = "ring-type")]
    device: String,

    /// File with details kept out of the device file. Can be repeated
    #[arg(long, value_name = "FILE")]
    overlay: Vec<PathBuf>,

    /// Pick one of the device's options. Can be repeated
    #[arg(long, value_name = "OPTION=CHOICE", value_parser = option_and_choice)]
    set: Vec<(String, String)>,

    /// Print the built-in devices and stop
    #[arg(long)]
    list_devices: bool,

    /// How to drive it
    #[arg(short, long, value_enum, default_value_t = Mode::default())]
    mode: Mode,

    /// Let programs on this computer connect on this port (0 picks one)
    #[arg(long, value_name = "PORT")]
    serve: Option<u16>,

    /// Don't advertise over Bluetooth
    #[arg(long)]
    no_bluetooth: bool,

    /// Wait for the pair key instead of pairing when a host needs it
    #[arg(long)]
    manual_pairing: bool,

    /// Refuse haptics until the host is enrolled too, which no real device
    /// does. For testing how a host takes a refusal
    #[arg(long)]
    strict: bool,

    /// Use the built-in gesture code even where the ring firmware's own is
    /// compiled in
    #[arg(long)]
    generic_engine: bool,

    /// Log more
    #[arg(short, long)]
    verbose: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Mode {
    /// A window (needs a build with the tauri-gui feature)
    Gui,
    /// Keys in this terminal
    Cli,
    /// No controls here: only --serve and Bluetooth
    Headless,
}

#[allow(clippy::derivable_impls)] // Depends on the build.
impl Default for Mode {
    fn default() -> Self {
        if cfg!(feature = "tauri-gui") {
            Self::Gui
        } else {
            Self::Cli
        }
    }
}

fn option_and_choice(text: &str) -> Result<(String, String), String> {
    text.split_once('=')
        .map(|(option, choice)| (option.into(), choice.into()))
        .ok_or_else(|| "expected option=choice".into())
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    tracing_subscriber::fmt()
        .with_max_level(if args.verbose {
            tracing::Level::DEBUG
        } else {
            tracing::Level::INFO
        })
        .with_writer(std::io::stderr)
        .init();

    if args.list_devices {
        for profile in ProfileRegistry::builtin().iter() {
            let note = if profile.example { " (made up)" } else { "" };
            println!("{}  {}{note}", profile.id, profile.name);
        }
        return Ok(());
    }

    let mut source = DeviceSource::open(&args.device, &args.overlay)?;
    source.options = args.set.into_iter().collect();
    source.generic_engine = args.generic_engine;
    if args.manual_pairing {
        source.pairing = Pairing::Manual;
    }
    if args.strict {
        source.policy = Policy::Enrolled;
    }
    let simulator =
        Simulator::start(source).with_context(|| format!("can't simulate \"{}\"", args.device))?;
    simulator.host.with(|device| {
        tracing::info!(
            "Simulating {} with the {} gesture code",
            device.profile().name,
            device.engine_name()
        );
    });

    if let Some(port) = args.serve {
        let (ready, address) = tokio::sync::oneshot::channel();
        let served = tokio::spawn(server::serve(simulator.clone(), port, |address| {
            let _ = ready.send(address);
        }));
        match address.await {
            Ok(address) => tracing::info!(
                "Open http://{address} for the window, ws://{address}/link to connect"
            ),
            // Gone without an address: it failed to start, and says why.
            Err(_) => return served.await?,
        }
    }

    let radio = !args.no_bluetooth && start_bluetooth(&simulator).await;
    match args.mode {
        Mode::Gui => run_window(simulator),
        Mode::Cli => run_keys(&simulator).await,
        Mode::Headless if args.serve.is_none() && !radio => {
            bail!("nothing could connect: add --serve, or Bluetooth")
        }
        Mode::Headless => run_headless(&simulator).await,
    }
}

/// Whether the device is on the air.
#[cfg(feature = "native-ble")]
async fn start_bluetooth(simulator: &Simulator) -> bool {
    match haptic_harmony_simulation::device::native::advertise(simulator.host.clone()).await {
        Ok(name) => {
            tracing::info!("Advertising over Bluetooth as \"{name}\"");
            true
        }
        Err(e) => {
            tracing::warn!("No Bluetooth: {e:#}");
            false
        }
    }
}

#[cfg(not(feature = "native-ble"))]
async fn start_bluetooth(_: &Simulator) -> bool {
    tracing::info!(
        "Built without Bluetooth (add the native-ble feature); --serve works without it"
    );
    false
}

#[cfg(feature = "tauri-gui")]
fn run_window(simulator: Simulator) -> Result<()> {
    haptic_harmony_simulation::window::run(simulator)
}

#[cfg(not(feature = "tauri-gui"))]
fn run_window(_: Simulator) -> Result<()> {
    bail!("this build has no window. Build with --features tauri-gui, or use --serve and a browser")
}

async fn run_headless(simulator: &Simulator) -> Result<()> {
    let mut events = simulator.host.events();
    loop {
        tokio::select! {
            event = events.recv() => match event {
                Ok(event) => println!("{}", serde_json::to_string(&event)?),
                Err(RecvError::Lagged(missed)) => tracing::warn!("{missed} events not shown"),
                Err(RecvError::Closed) => return Ok(()),
            },
            _ = tokio::signal::ctrl_c() => return Ok(()),
        }
    }
}

/// Puts the terminal back however the program ends.
struct RawTerminal;

impl RawTerminal {
    fn enter() -> Result<Self> {
        terminal::enable_raw_mode().context("this needs a terminal; try --mode headless")?;
        Ok(Self)
    }
}

impl Drop for RawTerminal {
    fn drop(&mut self) {
        let _ = terminal::disable_raw_mode();
    }
}

const KEYS: [(char, Gesture); 7] = [
    ('t', Gesture::Tap),
    ('d', Gesture::DoubleTap),
    ('h', Gesture::Hold),
    ('l', Gesture::SwipeLeft),
    ('r', Gesture::SwipeRight),
    ('+', Gesture::RotateCw),
    ('-', Gesture::RotateCcw),
];

async fn run_keys(simulator: &Simulator) -> Result<()> {
    let gestures = simulator.host.with(|d| d.profile().gestures.clone());
    println!("Gestures");
    for (key, gesture) in KEYS.iter().filter(|(_, g)| gestures.contains(g)) {
        println!("  {key}  {}", gesture.label().replace('_', " "));
    }
    println!("Device");
    println!("  1-9, 0  battery at 10 to 90, 100 percent");
    println!("  c  charger: on, not lined up, off");
    println!("  p  pair the connected hosts");
    println!("  i  status");
    println!("  q  quit");

    let _raw = RawTerminal::enter()?;
    let mut keys = EventStream::new();
    let mut events = simulator.host.events();
    loop {
        tokio::select! {
            key = keys.next() => match key {
                Some(Ok(Event::Key(key))) if key.kind == KeyEventKind::Press => {
                    match request_for(key, simulator) {
                        Key::Quit => return Ok(()),
                        Key::Send(request) => {
                            let show = request == Request::Status;
                            match simulator.handle(request) {
                                Ok(answer) if show => print!("{}\r\n", describe(&answer)),
                                Ok(_) => {}
                                Err(e) => print!("{e:#}\r\n"),
                            }
                        }
                        Key::Nothing => {}
                    }
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => return Err(e.into()),
                None => return Ok(()),
            },
            event = events.recv() => match event {
                Ok(event) => print!("{}\r\n", say(&event)),
                Err(RecvError::Lagged(missed)) => print!("({missed} events not shown)\r\n"),
                Err(RecvError::Closed) => return Ok(()),
            },
        }
    }
}

enum Key {
    Quit,
    Send(Request),
    Nothing,
}

fn request_for(key: KeyEvent, simulator: &Simulator) -> Key {
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    let gesture = |g: Gesture| {
        Key::Send(Request::Gesture {
            gesture: g.label().into(),
        })
    };
    match key.code {
        KeyCode::Esc => Key::Quit,
        KeyCode::Char('c') if control => Key::Quit,
        KeyCode::Enter => gesture(Gesture::Tap),
        KeyCode::Char(' ') => gesture(Gesture::Hold),
        KeyCode::Left => gesture(Gesture::SwipeLeft),
        KeyCode::Right => gesture(Gesture::SwipeRight),
        KeyCode::Up => gesture(Gesture::RotateCw),
        KeyCode::Down => gesture(Gesture::RotateCcw),
        KeyCode::Char('q') => Key::Quit,
        KeyCode::Char('i') => Key::Send(Request::Status),
        KeyCode::Char('p') => Key::Send(Request::Pair),
        KeyCode::Char('c') => Key::Send(Request::Charger {
            state: match simulator.status().charger {
                Charger::Off => Charger::On,
                Charger::On => Charger::Misaligned,
                Charger::Misaligned => Charger::Off,
            },
        }),
        KeyCode::Char('0') => Key::Send(Request::Battery { percent: 100.0 }),
        KeyCode::Char(c @ '1'..='9') => Key::Send(Request::Battery {
            percent: f32::from(c as u8 - b'0') * 10.0,
        }),
        KeyCode::Char(c) => KEYS
            .iter()
            .find(|(k, _)| *k == c)
            .map_or(Key::Nothing, |(_, g)| gesture(*g)),
        _ => Key::Nothing,
    }
}

fn describe(status: &serde_json::Value) -> String {
    status
        .as_object()
        .into_iter()
        .flatten()
        .map(|(key, value)| format!("  {}: {value}", key.replace('_', " ")))
        .collect::<Vec<_>>()
        .join("\r\n")
}

fn say(event: &SimEvent) -> String {
    match event {
        SimEvent::Gesture {
            gesture, sent_to, ..
        } => format!("{} (sent to {sent_to})", gesture.replace('_', " ")),
        SimEvent::RemoteKey { key } => format!("  as a remote: {}", key.replace('_', " ")),
        SimEvent::Haptic {
            pattern,
            duration_ms,
            reduced,
        } => format!(
            "buzz: {pattern:?}, {duration_ms} ms{}",
            if *reduced {
                ", weaker to save the battery"
            } else {
                ""
            }
        ),
        SimEvent::HapticRefused { reason } => format!("buzz refused: {reason}"),
        SimEvent::TouchIgnored { control } => {
            format!("{control}: touch ignored while buzzing")
        }
        SimEvent::Connected { central } => format!("host {central} connected"),
        SimEvent::Disconnected { central } => format!("host {central} disconnected"),
        SimEvent::Bonded { central } => format!("host {central} paired"),
        SimEvent::Settings { .. } => "settings changed by the host".into(),
        SimEvent::TooBig { bytes, limit } => {
            format!("not sent: {bytes} bytes, and the connection takes {limit}")
        }
        SimEvent::PoweredOff => "battery empty: off".into(),
        SimEvent::PoweredOn => "on".into(),
    }
}
