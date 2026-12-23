# ![](./icons/32x32.png) Gestura simulator

[![Rust](https://img.shields.io/badge/rust-1.85+-orange.svg)](https://www.rust-lang.org)
[![License](https://img.shields.io/badge/License-GPSL--1.1-blue.svg)](LICENSE)

Simulates Gestura hardware on a computer: its touch and motion sensors,
haptics, battery and charger, and the Bluetooth messages it sends and takes.
Apps connect to it the way they connect to the real thing.

What it simulates comes from a **device file**. The Haptica Harmony B1 ring is
one; so is a made-up desk dial that shows a device with nothing in common with
a ring. New hardware is a new file, not new code.

## Run it

```bash
git clone https://github.com/gestura-ai/haptic-harmony-simulator.git
cd haptic-harmony-simulator

# In the terminal
cargo run --no-default-features --features cli-only

# In a window
cargo run --no-default-features --features tauri-gui
```

You need Rust 1.85 or newer. On Linux, the window also needs
`libwebkit2gtk-4.1-dev`, `libxdo-dev`, `libayatana-appindicator3-dev` and
`librsvg2-dev`, and Bluetooth needs `libdbus-1-dev`. See
[SYSTEM_REQUIREMENTS.md](SYSTEM_REQUIREMENTS.md) for the other systems.

| Option | What it does |
|---|---|
| `--device <file or id>` | The device to simulate: a file, or a built-in one (`b1`, `desk_dial`) |
| `--list-devices` | Lists the built-in ones |
| `--overlay <file>` | Details kept out of the device file, merged over it |
| `--set <option>=<choice>` | Picks one of the device's options |
| `--mode gui`, `cli`, `headless` | A window, keys in the terminal, or neither |
| `--serve <port>` | Lets programs on this computer connect, and serves the window to a browser |
| `--no-bluetooth` | Stays off the air |
| `--manual-pairing` | A host that isn't paired is refused until you pair it |
| `--strict` | Also wants the host enrolled and the battery not low. No real device does; it is for testing how an app takes a refusal |

## Connect an app

**With no Bluetooth.** Start it with `--serve 47100`. From TypeScript:

```ts
import { GesturaRing } from "@gestura/ring-sdk";
import { connectSimulator } from "@gestura/ring-sdk/simulator";

const ring = await GesturaRing.open({ transport: await connectSimulator() });
ring.addEventListener("tap", () => console.log("tap"));
```

From Rust, in the same program, a `SimLink` is a `gestura_device::DeviceLink`,
the interface a Bluetooth connection has too:

```rust
let simulator = Simulator::start(DeviceSource::open("b1", &[])?)?;
let session = DeviceSession::open(Arc::new(simulator.host.link()?), &registry, on_event).await?;
simulator.host.with(|ring| ring.perform(Gesture::Tap))?;
```

From anything else, open a WebSocket to `ws://127.0.0.1:47100/link`
([messages](docs/WEBSOCKET.md)).

**Over real Bluetooth.** Build with `--features native-ble` (BlueZ,
CoreBluetooth or WinRT). The device then advertises as
"Haptica Harmony B1 Simulator" from this computer. On a Mac, use a second
computer or a phone to find it; see
[docs/VALIDATION_AND_OPERATIONS.md](docs/VALIDATION_AND_OPERATIONS.md).

## Describe a device

Copy [the desk dial's file](https://github.com/gestura-ai/gestura-sdk/blob/main/crates/gestura-device/devices/example-desk-dial.device.json)
and change it. It says what the controls are, which gestures they make, which
haptics it plays, how it is powered, and which numbers are guesses. A mistake
in the file is named when it loads:

```
the device file doesn't add up: no control can make a swipe_left
```

The format is documented in
[gestura-sdk/docs/DEVICES.md](https://github.com/gestura-ai/gestura-sdk/blob/main/docs/DEVICES.md).

## How close to the ring it is

The simulated B1 follows ring firmware 0.2.0 in what an app sees: the messages,
the joining of long commands and the limits on waveforms. The
[ring test cases](https://github.com/gestura-ai/gestura-sdk/tree/main/crates/gestura-device/conformance)
hold both to that.

Different from a ring:

- Pairing works at any time, or only on request with `--manual-pairing`.
- Nothing is remembered from one run to the next.
- It has no updates over the air.
- Readings are perfect: no noise, no weak touches.
- What counts as a gesture is the simulator's own choice, with thresholds that
  are easy to hit with a mouse. Don't read a ring's from them.

The default build also compiles the ring firmware's own code, so that the tests
can check that both give the agreed answers. That needs the `haptic-basic-firmware` repository, which is
private, in `../haptic-basic-firmware` or wherever `GESTURA_FIRMWARE_DIR`
points. `--no-default-features` builds without it.

## What is inside

| Path | |
|---|---|
| `src/device/mod.rs` | The simulated device: no I/O, its own clock |
| `src/device/engine.rs` | Turns sensor readings into gestures |
| `src/device/power.rs`, `haptic.rs`, `front.rs` | Battery and charger, haptic commands, the touch controller |
| `src/device/host.rs` | Runs a device in real time; `SimLink` |
| `src/device/control.rs`, `server.rs` | Driving it from outside; WebSocket |
| `src/device/native.rs` | Real Bluetooth |
| `src/window.rs`, `ui/src/` | The window |
| `src/emulator.rs`, `feedback.rs`, `mcp_mock.rs`, `transport_adapters.rs`, `connectivity/` | Stand-ins for the programs around a device. The simulator doesn't use them |

## Test

```bash
cargo test --no-default-features --features cli-only
cargo test --all-features   # needs the firmware repository
```

[docs/VALIDATION_AND_OPERATIONS.md](docs/VALIDATION_AND_OPERATIONS.md) lists
the checks for a release, and [docs/RELEASE_WORKFLOW.md](docs/RELEASE_WORKFLOW.md)
how to make one.

## License

Gestura Prosperity Software License 1.1 (GPSL-1.1); see [LICENSE](LICENSE).
