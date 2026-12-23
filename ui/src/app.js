// The simulator's window. It draws whatever device file is loaded and knows
// nothing about any particular device.

const $ = (id) => document.getElementById(id);

/** Sends one request to the simulator and resolves to its answer. */
let send;

const GESTURE_NAMES = {
  tap: "Tap",
  double_tap: "Double tap",
  hold: "Hold",
  swipe_left: "Swipe left",
  swipe_right: "Swipe right",
  rotate_cw: "Turn clockwise",
  rotate_ccw: "Turn back",
};

const words = (label) => label.replaceAll("_", " ");

function make(tag, properties = {}, ...children) {
  const element = Object.assign(document.createElement(tag), properties);
  element.append(...children);
  return element;
}

// ---- Talking to the simulator ----

/** In the desktop window the simulator is in the same program. */
async function connectInWindow(tauri) {
  send = (request) => tauri.core.invoke("control", { request });
  await tauri.event.listen("device", ({ payload }) => onEvent(payload));
}

/** In a browser it is at the other end of a WebSocket. */
function connectInBrowser() {
  return new Promise((resolve, reject) => {
    const socket = new WebSocket(`ws://${location.host}/control`);
    const waiting = new Map();
    let lastId = 0;
    send = (request) =>
      new Promise((done, failed) => {
        if (socket.readyState !== WebSocket.OPEN) {
          failed("The simulator stopped. Start it again and reload this page.");
          return;
        }
        lastId += 1;
        waiting.set(lastId, { done, failed });
        socket.send(JSON.stringify({ id: lastId, ...request }));
      });
    socket.onopen = resolve;
    socket.onclose = () => {
      reject("Can't reach the simulator.");
      $("link").textContent = "The simulator stopped";
      for (const { failed } of waiting.values()) failed("The simulator stopped.");
      waiting.clear();
    };
    socket.onmessage = ({ data }) => {
      const message = JSON.parse(data);
      if (message.event) {
        onEvent(message);
        return;
      }
      const { done, failed } = waiting.get(message.id) ?? {};
      waiting.delete(message.id);
      if ("error" in message) failed?.(message.error);
      else done?.(message.ok);
    };
  });
}

/** Sends a request, shows what went wrong if anything, and updates the page. */
async function ask(request) {
  try {
    const answer = await send(request);
    $("problem").hidden = true;
    if (answer && "uptime_ms" in answer) showStatus(answer);
    return answer;
  } catch (error) {
    $("problem").textContent = String(error);
    $("problem").hidden = false;
    return undefined;
  }
}

// ---- Drawing the device ----

/** A point on the ring, `degrees` clockwise from the top. */
function point(degrees, radius) {
  const angle = (degrees * Math.PI) / 180;
  return `${(radius * Math.sin(angle)).toFixed(2)} ${(-radius * Math.cos(angle)).toFixed(2)}`;
}

function drawRing(controls) {
  const svg = $("ring");
  svg.replaceChildren();
  const placed = controls.filter((control) => control.place);
  svg.toggleAttribute("hidden", placed.length === 0);
  const draw = (tag, attributes) => {
    const shape = document.createElementNS("http://www.w3.org/2000/svg", tag);
    for (const [key, value] of Object.entries(attributes)) shape.setAttribute(key, value);
    svg.append(shape);
  };
  draw("circle", { r: 45 });
  for (const { id, place } of placed) {
    const from = Math.min(place.from_deg, place.to_deg);
    const to = Math.max(place.from_deg, place.to_deg);
    const large = to - from > 180 ? 1 : 0;
    draw("path", {
      d: `M ${point(from, 45)} A 45 45 0 ${large} 1 ${point(to, 45)}`,
      "data-control": id,
    });
  }
  svg.setAttribute(
    "aria-label",
    `The device from the side, with ${placed.map((c) => c.label ?? words(c.id)).join(" and ")}`,
  );
}

function markTouched(id, touched) {
  $("ring").querySelector(`[data-control="${CSS.escape(id)}"]`)?.classList.toggle("touched", touched);
}

/** Calls back while a finger or the mouse is down on an element. */
function onTouch(element, { down, move, up }) {
  element.addEventListener("pointerdown", (event) => {
    if (event.button !== 0) return;
    element.setPointerCapture(event.pointerId);
    down(event);
  });
  element.addEventListener("pointermove", (event) => {
    if (element.hasPointerCapture(event.pointerId)) move?.(event);
  });
  // Fires after a release and after a cancel, once.
  element.addEventListener("lostpointercapture", up);
}

function padControl(control, name) {
  const button = make("button", { type: "button", className: "pad", textContent: name });
  const down = () => {
    markTouched(control.id, true);
    button.classList.add("down");
    ask({ do: "press", control: control.id });
  };
  const up = () => {
    markTouched(control.id, false);
    button.classList.remove("down");
    ask({ do: "release", control: control.id });
  };
  onTouch(button, { down, up });
  button.addEventListener("keydown", (event) => {
    if ((event.key === " " || event.key === "Enter") && !event.repeat) down();
  });
  button.addEventListener("keyup", (event) => {
    if (event.key === " " || event.key === "Enter") up();
  });
  return button;
}

function sliderControl(control, name) {
  const finger = make("i");
  const track = make("div", { className: "track", title: "Drag along it" }, finger);
  const at = (event) => {
    const box = track.getBoundingClientRect();
    const share = Math.min(1, Math.max(0, (event.clientX - box.left) / box.width));
    finger.style.left = `${share * 100}%`;
    return share;
  };
  onTouch(track, {
    down: (event) => {
      markTouched(control.id, true);
      track.classList.add("touched");
      ask({ do: "press", control: control.id, at: at(event) });
    },
    move: (event) => ask({ do: "slide", control: control.id, at: at(event) }),
    up: () => {
      markTouched(control.id, false);
      track.classList.remove("touched");
      ask({ do: "release", control: control.id });
    },
  });
  return make("div", { className: "control" }, make("span", { textContent: name }), track);
}

function encoderControl(control, name) {
  const step = (label, steps) =>
    make("button", {
      type: "button",
      textContent: label,
      onclick: () => ask({ do: "turn", control: control.id, steps }),
    });
  return make(
    "div",
    { className: "control" },
    make("span", { textContent: name }),
    make("div", { className: "row" }, step("One step back", -1), step("One step clockwise", 1)),
  );
}

const CONTROLS = {
  touch_pad: padControl,
  button: padControl,
  touch_slider: sliderControl,
  encoder: encoderControl,
  // Moved with the whole gestures below.
  motion: () => "",
};

const KEYS = {
  tap: "t",
  double_tap: "d",
  hold: "h",
  swipe_left: "ArrowLeft",
  swipe_right: "ArrowRight",
  rotate_cw: "ArrowUp",
  rotate_ccw: "ArrowDown",
};
const KEY_NAMES = { ArrowLeft: "←", ArrowRight: "→", ArrowUp: "↑", ArrowDown: "↓" };

let gestures = [];

async function showDevice() {
  const profile = await ask({ do: "profile" });
  if (!profile) return;
  gestures = profile.gestures;
  document.title = `${profile.name} simulator`;
  $("name").textContent = profile.name;
  $("about").textContent = [
    profile.example ? "Made-up device" : profile.vendor,
    profile.estimated?.length ? `estimated numbers: ${profile.estimated.join(", ")}` : "",
  ]
    .filter(Boolean)
    .join(" · ");
  drawRing(profile.controls);
  $("controls").replaceChildren(
    ...profile.controls.map((control) =>
      CONTROLS[control.kind](control, control.label ?? words(control.id)),
    ),
  );
  $("gestures").replaceChildren(
    ...gestures.map((gesture) => {
      const key = KEYS[gesture];
      return make("button", {
        type: "button",
        textContent: GESTURE_NAMES[gesture] ?? words(gesture),
        title: `Key: ${KEY_NAMES[key] ?? key}`,
        onclick: () => ask({ do: "gesture", gesture }),
      });
    }),
  );
  $("battery").hidden = profile.power.source !== "battery";
  const options = profile.options ?? [];
  $("options").hidden = options.length === 0;
  $("choices").replaceChildren(
    ...options.map((option) => {
      const select = make(
        "select",
        {
          onchange: async () => {
            await ask({ do: "option", option: option.id, choice: select.value });
            await showDevice();
          },
        },
        ...option.choices.map(({ id, title }) => make("option", { value: id, textContent: title })),
      );
      select.value = profile.chosen[option.id] ?? option.default;
      return make("label", {}, option.title, select);
    }),
  );
  await ask({ do: "status" });
}

// ---- Showing how it is ----

function minutes(total) {
  if (total < 90) return `${total} min`;
  if (total < 48 * 60) return `${Math.round(total / 60)} h`;
  return `${Math.round(total / 1440)} days`;
}

function setUnlessHeld(input, value) {
  if (document.activeElement !== input || !input.matches(":active")) input.value = value;
}

function showStatus(status) {
  $("link").textContent = status.off
    ? "Off: the battery is empty"
    : `${status.hosts} connected, ${status.bonded_hosts} paired`;
  if (status.battery_percent !== null) {
    $("percent").textContent = `${Math.round(status.battery_percent)}%`;
    setUnlessHeld($("battery-level"), status.battery_percent);
    document.querySelector(`[name=charger][value=${status.charger}]`).checked = true;
  }
  $("degrees").textContent = `${Math.round(status.temperature_c)} °C`;
  setUnlessHeld($("temperature"), status.temperature_c);
  const charging = status.charging ? "yes" : (status.not_charging_because ?? "no");
  const rows = [
    ...(status.battery_percent === null
      ? [["Power", "plugged in"]]
      : [
          ["Voltage", `${(status.battery_mv / 1000).toFixed(2)} V`],
          ["Charging", charging],
          [
            status.charging ? "Full in" : status.active ? "Lasts in use" : "Lasts resting",
            status.minutes_left === null ? "unknown" : minutes(status.minutes_left),
          ],
        ]),
    ["Awake", status.active ? "yes" : "resting"],
    ["Sensitivity", `${status.sensitivity_percent}%`],
    ["Raw stream", status.raw_stream ? "on" : "off"],
    ["Works as a remote", status.remote_control ? "yes" : "no"],
    ["Gesture code", status.engine],
  ];
  $("status").replaceChildren(
    ...rows.flatMap(([name, value]) => [
      make("dt", { textContent: name }),
      make("dd", { textContent: value }),
    ]),
  );
}

const EVENTS = {
  gesture: (e) => `${GESTURE_NAMES[e.gesture] ?? words(e.gesture)}, sent to ${e.sent_to}`,
  remote_key: (e) => `As a remote: ${words(e.key)}`,
  haptic: (e) => `Buzz: ${words(e.pattern)}, ${e.duration_ms} ms${e.reduced ? ", weaker" : ""}`,
  haptic_refused: (e) => `Buzz refused: ${e.reason}`,
  touch_ignored: () => "Touch ignored while buzzing",
  connected: (e) => `Host ${e.central} connected`,
  disconnected: (e) => `Host ${e.central} left`,
  bonded: (e) => `Host ${e.central} paired`,
  settings: () => "Settings changed by the host",
  too_big: (e) => `Not sent: ${e.bytes} bytes, and the connection takes ${e.limit}`,
  powered_off: () => "Off: the battery is empty",
  powered_on: () => "On",
};

function onEvent(event) {
  const text = EVENTS[event.event]?.(event) ?? words(event.event);
  const time = new Date();
  const entry = make(
    "li",
    {},
    make("time", { dateTime: time.toISOString(), textContent: time.toLocaleTimeString() }),
    text,
  );
  $("log").prepend(entry);
  while ($("log").children.length > 200) $("log").lastChild.remove();
  if (event.event === "gesture" || event.event === "haptic") $("felt").textContent = text;
  if (event.event === "haptic") {
    const touch = $("controls").parentElement;
    touch.classList.remove("buzz");
    // Reading the size restarts the animation.
    void touch.offsetWidth;
    touch.classList.add("buzz");
  }
  if (!["gesture", "remote_key"].includes(event.event)) ask({ do: "status" });
}

// ---- Starting ----

$("battery-level").addEventListener("input", ({ target }) =>
  ask({ do: "battery", percent: target.valueAsNumber }),
);
$("temperature").addEventListener("input", ({ target }) =>
  ask({ do: "temperature", celsius: target.valueAsNumber }),
);
$("charger").addEventListener("change", ({ target }) =>
  ask({ do: "charger", state: target.value }),
);
$("pair").addEventListener("click", () => ask({ do: "pair" }));
addEventListener("keydown", (event) => {
  if (event.repeat || event.ctrlKey || event.metaKey || event.altKey) return;
  if (event.target.closest("input, select")) return;
  const gesture = gestures.find((g) => KEYS[g] === event.key);
  if (!gesture) return;
  event.preventDefault();
  ask({ do: "gesture", gesture });
});

try {
  await (window.__TAURI__ ? connectInWindow(window.__TAURI__) : connectInBrowser());
  await showDevice();
  setInterval(() => ask({ do: "status" }), 2000);
} catch (error) {
  $("link").textContent = String(error);
}
