# Connecting over WebSocket

`--serve <port>` listens on this computer only. Web pages from anywhere else
are refused.

## `/link`: be the app

Each socket is one connected host. All messages are JSON; `value` is base64.

The device speaks first:

```json
{"op":"connected","name":"Haptica Harmony B1","mtu":498,
 "characteristics":[{"name":"gesture_event","uuid":"e3b742d4-51c9-4f0e-9d26-7a48c1f0b9be"}]}
```

or `{"op":"refused","reason":"…"}` when it already has all the hosts it takes.

| You send | You get |
|---|---|
| `{"op":"read","id":1,"characteristic":"config"}` | `{"op":"done","id":1,"value":"gAD/AQ=="}` |
| `{"op":"write","id":2,"characteristic":"haptic_command","value":"…"}` | `{"op":"done","id":2}` |
| `{"op":"subscribe","id":3,"characteristic":"gesture_event"}` | `{"op":"done","id":3}`, then `{"op":"notify","characteristic":"gesture_event","value":"…"}` each time |
| `{"op":"unsubscribe","id":4,"characteristic":"gesture_event"}` | `{"op":"done","id":4}` |

A refusal carries the Bluetooth error the device would answer with:
`{"op":"failed","id":2,"code":5,"error":"insufficient_authentication"}`.

A write carries at most 512 bytes, as over Bluetooth. Send a longer haptic
command, such as a waveform, as several writes of at most `mtu` − 3 bytes each;
the device joins them until the JSON is complete.

## `/control`: be the wearer

```json
{"id":1,"do":"gesture","gesture":"swipe_left"}
```

is answered with `{"id":1,"ok":{"made":["swipe_left"]}}`, or with `error` and
the reason. Everything that happens to the device also arrives here, without an
`id`: `{"event":"haptic","pattern":"tick","duration_ms":15,"reduced":false}`.

| `do` | With |
|---|---|
| `gesture` | `gesture` |
| `press`, `slide`, `release` | `control`; `at` from 0 to 1 along a slider |
| `turn` | `control`, `steps`, clockwise positive |
| `battery` | `percent` |
| `charger` | `state`: `off`, `misaligned`, `on` |
| `temperature` | `celsius` |
| `sensor_fault` | `on` |
| `pair`, `enroll` | |
| `revoke` | `reason` |
| `option` | `option`, `choice`; restarts the device |
| `profile`, `status` | |

A browser that opens `http://127.0.0.1:<port>/` gets the simulator's window.
