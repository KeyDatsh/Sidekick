'use strict';
// The Command Deck: the control window drawn as a full-screen HUD. Loaded before main.js and used by it;
// it only defines things, so main.js's helpers (h, ui, call…) are there by the time any of it runs.
//
// The shell (top bar, side panels, the Core, the command line) is built once and kept: a full redraw
// would restart the Core's animation and drop what is being typed. Each part has its own paint
// function; `draw()` in main.js calls them, events call only the ones they change.

// Modules of the deck, in the order of the top bar. 'deck' is the home: the Core and the conversation.
const DECK_NAV = [
  ['deck', 'Deck'], ['tasks', 'Missions'], ['inbox', 'Inbox'], ['calendar', 'Calendar'], ['report', 'Debrief'], ['notes', 'Memory'], ['library', 'Library'],
  ['transcript', 'Transcript'], ['meeting', 'Meeting'],
];
const HOME_VIEWS = ['deck', 'start'];
// How long a failed reply keeps the Core red.
const ALERT_MS = 20_000;
// Calendar events are fetched over the network: at most this often.
const CALENDAR_EVERY_MS = 10 * 60_000;

const deck = {
  shell: null, // the kept elements, see deckShell()
  status: null, // the last deck_status reading
  calendar: null, // { at, day, events, error }
  errorAt: 0, // when the latest reply failed
  polling: null,
};

const svgNs = 'http://www.w3.org/2000/svg';
function svg(tag, attrs, ...children) {
  const el = document.createElementNS(svgNs, tag);
  for (const [k, v] of Object.entries(attrs || {})) el.setAttribute(k, v);
  el.append(...children);
  return el;
}

// The Core, drawn in 3D on a canvas: an armillary sphere. In the middle a glass sphere with a nucleus
// and a net of neurons that signals run through; around it thin rings on several levels and in many
// planes, one on each level (each a flat ribbon), each passing behind the sphere and in
// front of it, drawn as fine glowing tubes that dim with depth. It sways, turns towards the pointer (--tilt-x/--tilt-y, deck.js coreTilt) and takes
// the colour of --core-rgb. How it moves follows the `state-…` class of the deck or the HUD block:
// standing by, thinking, working (a burst at each step: the element's stepAt), speaking (a burst from
// the nucleus on each word: --beat), listening (the microphone: --mic).
function coreElement(size) {
  const el = h(`div.core${size ? `.${size}` : ''}`, {}, h('canvas.core-canvas', { ariaHidden: 'true' }));
  coreSphere(el);
  return el;
}

// How each state moves: the turn of the neurons (radians a second), signals started a second, and
// how often a signal reaching a neuron sets off the next.
const CORE_STATE = {
  idle: { spin: 0.12, rate: 1.2, chain: 0.3 },
  listening: { spin: 0.18, rate: 3, chain: 0.35 },
  thinking: { spin: 0.34, rate: 12, chain: 0.5 },
  working: { spin: 0.75, rate: 26, chain: 0.55 },
  speaking: { spin: 0.2, rate: 1.5, chain: 0.35 },
  authorize: { spin: 0.14, rate: 3, chain: 0.3 },
  alert: { spin: 0.24, rate: 6, chain: 0.35 },
};
// The rings, one on each level (radius r, in sphere radii), each in its own plane: tilted by `a` about
// x and turned by `b` about the vertical axis; `spin`: turns a second about their own centre at
// standing by. Each is a flat ribbon `band` wide (in sphere radii, 0.07 if not given); `alt`: Mix's rose.
const RINGS = [
  { r: 1.22, a: 1.15, b: 0.3, spin: 0.2, width: 1.3, alpha: 0.85 },
  { r: 1.42, a: -0.55, b: 1.2, spin: -0.12, width: 1.5, alpha: 0.85, alt: true },
  { r: 1.62, a: 0.3, b: -0.9, spin: 0.08, width: 1.2, alpha: 0.8 },
  { r: 1.82, a: 1.5, b: 2.0, spin: -0.06, width: 1.1, alpha: 0.7, alt: true },
  { r: 2.02, a: 0.75, b: -2.3, spin: 0.045, width: 1.4, alpha: 0.75 },
  { r: 2.22, a: -1.25, b: 0.7, spin: -0.03, width: 1.1, alpha: 0.65, alt: true },
  { r: 2.45, a: Math.PI / 2, b: 0, spin: 0.01, width: 1.4, alpha: 0.85 },
];

function coreSphere(el) {
  const canvas = el.firstChild;
  const ctx = canvas.getContext('2d');
  const born = performance.now();
  let seen = false;
  let world = null;
  let last = born;
  let colourAt = 0;
  const rgb = [79, 216, 255];
  let target = [79, 216, 255];
  let ringTarget = target;
  const ringRgb = [79, 216, 255];
  const look = { x: 0, y: 0 };
  let lastBeat = 0;
  let lastStep = 0;
  let ringFlash = -1e9;
  let spin = 0;
  let speed = 0.12;
  const spins = RINGS.map(() => Math.random());
  // Each ring's plane also turns, about the vertical axis and about x, one way or the other in turn,
  // so the rings move against each other: the angles turned so far.
  const tumble = RINGS.map(() => [0, 0]);

  const build = (small) => {
    const count = small ? 22 : 86;
    const nodes = [{ x: 0, y: 0, z: 0, flash: -1e9 }];
    while (nodes.length < count) {
      const [x, y, z] = [Math.random() * 2 - 1, Math.random() * 2 - 1, Math.random() * 2 - 1];
      const d = x * x + y * y + z * z;
      if (d > 1 || d < 0.08) continue;
      nodes.push({ x: x * 0.8, y: y * 0.8, z: z * 0.8, flash: -1e9 });
    }
    const edges = [];
    const adj = nodes.map(() => []);
    const have = new Set();
    nodes.forEach((a, i) => {
      const near = nodes.map((b, j) => [j, (a.x - b.x) ** 2 + (a.y - b.y) ** 2 + (a.z - b.z) ** 2])
        .filter(([j]) => j !== i).sort((p, q) => p[1] - q[1]).slice(0, i === 0 ? 8 : 3);
      for (const [j] of near) {
        const key = i < j ? `${i}-${j}` : `${j}-${i}`;
        if (have.has(key)) continue;
        have.add(key);
        edges.push([i, j]);
        adj[i].push(edges.length - 1);
        adj[j].push(edges.length - 1);
      }
    });
    return { small, nodes, edges, adj, pulses: [] };
  };

  const fire = (from, now, avoid = -1) => {
    const w = world;
    if (w.pulses.length > (w.small ? 40 : 190)) return;
    const choices = w.adj[from].filter((e) => e !== avoid);
    if (!choices.length) return;
    const e = choices[Math.floor(Math.random() * choices.length)];
    w.pulses.push({ e, from, to: w.edges[e][0] === from ? w.edges[e][1] : w.edges[e][0], t: 0, dur: 0.3 + Math.random() * 0.45 });
  };

  const frame = (now) => {
    if (!el.isConnected) {
      // Never put on the page (a redraw that kept the old one), or taken off it: stop.
      if (!seen && now - born < 3000) requestAnimationFrame(frame);
      return;
    }
    seen = true;
    requestAnimationFrame(frame);
    const css = el.clientWidth;
    if (document.hidden || !css || el.offsetParent === null) return;
    const small = css < 90;
    // 60 frames a second while busy or speaking, 30 when standing by or small: a 144 Hz screen would
    // draw it far more often for nothing.
    const busyState = el.closest('[class*="state-"]')?.className.match(/state-(thinking|working|speaking|listening)/);
    if (now - last < (small || !busyState ? 33 : 16)) return;
    const dt = Math.min(0.05, (now - last) / 1000);
    last = now;
    if (!world || world.small !== small) world = build(small);
    const dpr = window.devicePixelRatio || 1;
    const size = Math.round(css * 1.4 * dpr);
    if (canvas.width !== size) canvas.width = canvas.height = size;

    // What to show: the state, the colours, the word and the microphone, where the pointer is.
    const holder = el.closest('[class*="state-"]');
    const state = holder?.className.match(/state-(\w+)/)?.[1] || 'idle';
    const conf = CORE_STATE[state] || CORE_STATE.idle;
    if (now - colourAt > 300) {
      colourAt = now;
      const c = getComputedStyle(el).getPropertyValue('--core-rgb').split(',').map(Number);
      if (c.length === 3 && c.every((v) => !Number.isNaN(v))) target = c;
      const mix = el.closest('.mode-mix') || document.body.dataset.mode === 'mix';
      ringTarget = mix && state !== 'authorize' && state !== 'alert' ? [255, 122, 217] : target;
    }
    for (let i = 0; i < 3; i++) {
      rgb[i] += (target[i] - rgb[i]) * Math.min(1, dt * 4);
      ringRgb[i] += (ringTarget[i] - ringRgb[i]) * Math.min(1, dt * 4);
    }
    const root = document.documentElement.style;
    const beat = parseFloat(root.getPropertyValue('--beat')) || 0;
    const mic = state === 'listening' ? parseFloat(root.getPropertyValue('--mic')) || 0 : 0;
    look.x += ((parseFloat(el.style.getPropertyValue('--tilt-x')) || 0) - look.x) * Math.min(1, dt * 5);
    look.y += ((parseFloat(el.style.getPropertyValue('--tilt-y')) || 0) - look.y) * Math.min(1, dt * 5);

    // Motion.
    const w = world;
    speed += (conf.spin - speed) * Math.min(1, dt * 2);
    spin += speed * dt;
    RINGS.forEach((o, i) => {
      const k = speed / 0.12;
      spins[i] += dt * (o.spin || 0) * k;
      const way = i % 2 ? -1 : 1;
      tumble[i][0] += dt * way * (0.05 + 0.025 * (i % 3)) * k;
      tumble[i][1] += dt * -way * (0.09 + 0.03 * ((i + 1) % 3)) * k;
    });
    if (Math.random() < (conf.rate + mic * 40) * dt) fire(Math.random() < 0.3 ? 0 : Math.floor(Math.random() * w.nodes.length), now);
    if (beat > lastBeat + 0.15) for (let i = 0; i < 3 + beat * 7; i++) fire(0, now);
    lastBeat = beat;
    if (el.stepAt && el.stepAt !== lastStep) {
      lastStep = el.stepAt;
      ringFlash = now;
      for (let i = 0; i < 18; i++) fire(Math.floor(Math.random() * w.nodes.length), now);
    }
    for (const p of w.pulses) p.t += dt / p.dur * (0.7 + speed);
    for (const p of w.pulses.filter((q) => q.t >= 1)) {
      w.nodes[p.to].flash = now;
      if (Math.random() < conf.chain) fire(p.to, now, p.e);
    }
    w.pulses = w.pulses.filter((p) => p.t < 1);

    // The view: the Core tilted a little, swaying, turned towards the pointer.
    const t = now / 1000;
    const ax = 0.36 + 0.05 * Math.sin(t * 0.21) + look.x * Math.PI / 180 * 0.7;
    const az = -0.3 + 0.05 * Math.sin(t * 0.13);
    const ay = look.y * Math.PI / 180 * 0.7;
    const [cx, sx, cz, sz, cy, sy] = [Math.cos(ax), Math.sin(ax), Math.cos(az), Math.sin(az), Math.cos(ay), Math.sin(ay)];
    const view = (x, y, z) => {
      let y1 = y * cx - z * sx; let z1 = y * sx + z * cx; // tilt
      const x2 = x * cz - y1 * sz; y1 = x * sz + y1 * cz; // roll
      const x3 = x2 * cy + z1 * sy; z1 = -x2 * sy + z1 * cy; // turn
      return [x3, y1, z1];
    };
    const half = size / 2;
    const R = size / 2 / 2.85;
    const D = 7;
    const project = ([x, y, z]) => {
      const k = D / (D - z);
      return [half + x * R * k, half - y * R * k, z, k];
    };
    const col = (c, a) => `rgba(${c[0] | 0},${c[1] | 0},${c[2] | 0},${Math.max(0, Math.min(1, a)).toFixed(3)})`;
    const light = rgb.map((v) => v + (255 - v) * 0.6);

    ctx.clearRect(0, 0, size, size);
    // The halo.
    let g = ctx.createRadialGradient(half, half, R * 0.6, half, half, R * 2.2);
    g.addColorStop(0, col(rgb, 0.16 + beat * 0.14 + mic * 0.2));
    g.addColorStop(1, col(rgb, 0));
    ctx.fillStyle = g;
    ctx.fillRect(0, 0, size, size);

    // A ring flashes with each step taken.
    const flash = 1 + 1.6 * Math.exp(-(now - ringFlash) / 450);
    // The rings: far pieces before the sphere, near ones after it. Each is drawn in short runs, each
    // run as bright as it is near, as a soft glow under a fine bright line.
    const ringPoint = (o, ang, n) => {
      const ta = o.a + tumble[n][0];
      const x = Math.cos(ang) * o.r; const z = Math.sin(ang) * o.r;
      const y1 = (o.yc || 0) * Math.cos(ta) - z * Math.sin(ta);
      const z1 = (o.yc || 0) * Math.sin(ta) + z * Math.cos(ta);
      const b = o.b + tumble[n][1];
      return view(x * Math.cos(b) + z1 * Math.sin(b), y1, -x * Math.sin(b) + z1 * Math.cos(b));
    };
    const rings = (near) => {
      ctx.lineCap = 'round';
      RINGS.forEach((o, n) => {
        const c = o.alt ? ringRgb : rgb;
        const bright = c.map((v) => v + (255 - v) * 0.45);
        const shift = spins[n] * Math.PI * 2;
        const depthOf = (z) => 0.25 + 0.75 * Math.min(1, Math.max(0, (z + 2.2) / 4.4));
        if (o.dots) {
          // In three paths by depth, one fill each.
          const paths = [new Path2D(), new Path2D(), new Path2D()];
          for (let i = 0; i < o.dots; i++) {
            const p = ringPoint(o, (i / o.dots) * Math.PI * 2 + shift, n);
            if ((p[2] >= 0) !== near) continue;
            const [px, py, z, k] = project(p);
            const r = Math.max(0.7, dpr * o.width * 0.75 * k);
            paths[z < -0.8 ? 0 : z < 0.8 ? 1 : 2].rect(px - r, py - r, r * 2, r * 2);
          }
          paths.forEach((path, band) => {
            ctx.fillStyle = col(bright, o.alpha * (0.35 + band * 0.32) * flash);
            ctx.fill(path);
          });
          return;
        }
        // A flat ribbon `band` wide: wide where it faces us, a thin line where it turns edge on.
        const half = (o.band || 0.07) / 2;
        const edge = (rr) => ({ ...o, r: rr });
        const steps = 96;
        const runs = 6;
        for (let run = 0; run < runs; run++) {
          const from = (run * steps) / runs;
          const mid = ringPoint(o, ((from + steps / runs / 2) / steps) * Math.PI * 2 + shift, n);
          if ((mid[2] >= 0) !== near) continue;
          const d = depthOf(mid[2]);
          const outer = []; const inner = [];
          for (let i = from; i <= from + steps / runs; i++) {
            const ang = (i / steps) * Math.PI * 2 + shift;
            outer.push(project(ringPoint(edge(o.r + half), ang, n)));
            inner.push(project(ringPoint(edge(o.r - half), ang, n)));
          }
          ctx.beginPath();
          outer.forEach(([x, y], i) => (i ? ctx.lineTo(x, y) : ctx.moveTo(x, y)));
          for (let i = inner.length - 1; i >= 0; i--) ctx.lineTo(inner[i][0], inner[i][1]);
          ctx.closePath();
          ctx.fillStyle = col(c, o.alpha * d * 0.38 * flash);
          ctx.fill();
          ctx.strokeStyle = col(bright, o.alpha * d * flash);
          ctx.lineWidth = Math.max(0.6, dpr * 0.8);
          ctx.beginPath();
          outer.forEach(([x, y], i) => (i ? ctx.lineTo(x, y) : ctx.moveTo(x, y)));
          inner.forEach(([x, y], i) => (i ? ctx.lineTo(x, y) : ctx.moveTo(x, y)));
          ctx.stroke();
        }
      });
    };
    rings(false);

    // The sphere: dark glass, with what is inside seen through it.
    const Rp = R * (1 + beat * 0.03);
    g = ctx.createRadialGradient(half - Rp * 0.35, half - Rp * 0.4, Rp * 0.1, half, half, Rp);
    g.addColorStop(0, col(light, 0.2));
    g.addColorStop(0.55, col(rgb, 0.08));
    g.addColorStop(1, 'rgba(2,6,10,0.72)');
    ctx.beginPath();
    ctx.arc(half, half, Rp, 0, Math.PI * 2);
    ctx.fillStyle = g;
    ctx.fill();
    ctx.save();
    ctx.clip();
    ctx.globalCompositeOperation = 'lighter';
    const spun = w.nodes.map((n) => {
      const x = n.x * Math.cos(spin) - n.z * Math.sin(spin);
      const z = n.x * Math.sin(spin) + n.z * Math.cos(spin);
      return project(view(x, n.y, z));
    });
    // The links, in three paths by depth (one stroke each, not one a link).
    ctx.lineWidth = Math.max(0.6, dpr * 0.7);
    for (let band = 0; band < 3; band++) {
      ctx.beginPath();
      for (const [i, j] of w.edges) {
        const a = spun[i]; const b = spun[j];
        const z = (a[2] + b[2]) / 2;
        if ((z < -0.3 ? 0 : z < 0.3 ? 1 : 2) !== band) continue;
        ctx.moveTo(a[0], a[1]); ctx.lineTo(b[0], b[1]);
      }
      ctx.strokeStyle = col(rgb, 0.1 + band * 0.11);
      ctx.stroke();
    }
    for (const p of w.pulses) {
      const a = spun[p.from]; const b = spun[p.to];
      const at = (u) => [a[0] + (b[0] - a[0]) * u, a[1] + (b[1] - a[1]) * u];
      const [hx, hy] = at(p.t); const [tx, ty] = at(Math.max(0, p.t - 0.3));
      ctx.strokeStyle = col(light, 0.7); ctx.lineWidth = dpr * 1.4;
      ctx.beginPath(); ctx.moveTo(tx, ty); ctx.lineTo(hx, hy); ctx.stroke();
      ctx.fillStyle = col(light, 0.9);
      ctx.beginPath(); ctx.arc(hx, hy, dpr * 1.6, 0, Math.PI * 2); ctx.fill();
    }
    w.nodes.forEach((n, i) => {
      if (i === 0) return;
      const [px, py, z, k] = spun[i];
      const lit = Math.exp(-(now - n.flash) / 260);
      const depth = 0.35 + 0.65 * (z + 1) / 2;
      ctx.fillStyle = col(lit > 0.05 ? light : rgb, depth * (0.55 + lit));
      ctx.beginPath(); ctx.arc(px, py, dpr * k * (w.small ? 0.8 : 1.5) * (1 + lit * 1.4), 0, Math.PI * 2); ctx.fill();
    });
    // The nucleus: it swells with each word and with the voice heard.
    const think = state === 'thinking' ? 0.5 + 0.5 * Math.sin(t * 2.8) : 0;
    const nr = Rp * (0.2 + beat * 0.22 + mic * 0.25 + think * 0.06 + Math.exp(-(now - w.nodes[0].flash) / 300) * 0.04);
    g = ctx.createRadialGradient(half, half, 0, half, half, nr * 1.8);
    g.addColorStop(0, 'rgba(255,255,255,0.95)');
    g.addColorStop(0.18, col(light, 0.85));
    g.addColorStop(0.5, col(rgb, 0.35));
    g.addColorStop(1, col(rgb, 0));
    ctx.fillStyle = g;
    ctx.beginPath(); ctx.arc(half, half, nr * 1.8, 0, Math.PI * 2); ctx.fill();
    ctx.restore();
    // The rim (brighter at the edge, as glass is) and the light on it.
    g = ctx.createRadialGradient(half, half, Rp * 0.7, half, half, Rp);
    g.addColorStop(0, col(rgb, 0));
    g.addColorStop(1, col(rgb, 0.5 + beat * 0.35));
    ctx.fillStyle = g;
    ctx.beginPath(); ctx.arc(half, half, Rp, 0, Math.PI * 2); ctx.fill();
    g = ctx.createRadialGradient(half - Rp * 0.42, half - Rp * 0.48, 0, half - Rp * 0.42, half - Rp * 0.48, Rp * 0.45);
    g.addColorStop(0, 'rgba(255,255,255,0.22)');
    g.addColorStop(1, 'rgba(255,255,255,0)');
    ctx.fillStyle = g;
    ctx.beginPath(); ctx.arc(half, half, Rp, 0, Math.PI * 2); ctx.fill();
    ctx.strokeStyle = col(light, 0.55);
    ctx.lineWidth = Math.max(1, dpr * 1.1);
    ctx.beginPath(); ctx.arc(half, half, Rp, 0, Math.PI * 2); ctx.stroke();

    rings(true);
  };
  requestAnimationFrame(frame);
}

// The pointer tilts the deck's Core a little: it turns towards it.
let tiltFrame = 0;
function coreTilt(e) {
  if (tiltFrame) return;
  tiltFrame = requestAnimationFrame(() => {
    tiltFrame = 0;
    const core = deck.shell?.core;
    if (!core) return;
    const r = core.getBoundingClientRect();
    const dx = Math.max(-1, Math.min(1, (e.clientX - (r.left + r.width / 2)) / (window.innerWidth / 2)));
    const dy = Math.max(-1, Math.min(1, (e.clientY - (r.top + r.height / 2)) / (window.innerHeight / 2)));
    core.style.setProperty('--tilt-y', `${(dx * 14).toFixed(2)}deg`);
    core.style.setProperty('--tilt-x', `${(-dy * 14).toFixed(2)}deg`);
  });
}

// While a reply is spoken, --beat (0 to 1) rises at the start of each word and falls away, for the
// Core to pulse with. The words come with the `speech` event (tts.rs): when it started, and each
// word's offset and strength.
const speech = { at: 0, beats: [], frame: 0 };
function speechBeats(payload) {
  speech.at = payload.at;
  speech.beats = payload.beats || [];
  cancelAnimationFrame(speech.frame);
  const root = document.documentElement;
  const end = speech.beats.length ? speech.beats.at(-1)[0] + 700 : 0;
  const step = () => {
    const t = Date.now() - speech.at;
    if (t > end) {
      root.style.setProperty('--beat', '0');
      // Back to standing by.
      if (ui.snap) setTimeout(() => (CONTROL ? deck.shell && paintCore() : draw()), 450);
      return;
    }
    let beat = 0;
    for (const [at, strength] of speech.beats) {
      if (at > t) break;
      beat = Math.max(beat, strength * Math.exp(-(t - at) / 150));
    }
    root.style.setProperty('--beat', beat.toFixed(3));
    speech.frame = requestAnimationFrame(step);
  };
  step();
}

// The Core's state, from what the assistant and the voice report.
function coreState() {
  const a = ui.snap?.assistant;
  if (!a) return 'idle';
  if (a.confirm) return 'authorize';
  if (a.listening !== null && a.listening !== undefined) return 'listening';
  // Working once it takes steps (tools, the web); thinking before.
  if (a.busy) return a.steps.length ? 'working' : 'thinking';
  if (deck.status?.speaking || Date.now() - speech.at < (speech.beats.at(-1)?.[0] ?? -1e9) + 400) return 'speaking';
  if (Date.now() - deck.errorAt < ALERT_MS) return 'alert';
  return 'idle';
}

const STATE_LABEL = {
  idle: 'Standing by', listening: 'Listening', thinking: 'Thinking', working: 'Working', speaking: 'Speaking',
  authorize: 'Authorization required', alert: 'Alert',
};

const greeting = () => {
  const hour = new Date().getHours();
  return hour < 5 ? 'Good night' : hour < 12 ? 'Good morning' : hour < 18 ? 'Good afternoon' : 'Good evening';
};

const two = (n) => String(n).padStart(2, '0');
const clockText = (d) => `${two(d.getHours())}:${two(d.getMinutes())}`;
const ago = (iso) => {
  const m = Math.max(0, Math.round((Date.now() - new Date(iso)) / 60_000));
  return m < 1 ? 'now' : m < 60 ? `${m} min ago` : `${Math.round(m / 6) / 10} h ago`;
};
const until = (date) => {
  const m = Math.round((date - Date.now()) / 60_000);
  return m < 60 ? `in ${m} min` : `in ${Math.floor(m / 60)} h ${two(m % 60)}`;
};

// A HUD panel: a label, an optional figure on the right, and its body.
function hudPanel(cls, label, figure, ...body) {
  return h(`section.hud${cls ? `.${cls}` : ''}`, {},
    h('div.hud-head', {}, h('span.hud-label', {}, label), figure !== null && figure !== undefined && h('span.hud-figure', {}, figure)),
    ...body);
}

// Panels fold to their head and a one-line summary; a click on the head opens or folds them. What
// was folded is kept between launches. The ones that only say how things stand start folded.
const FOLDED_AT_FIRST = { protocols: true, memory: true, ops: true, limits: true, systems: true, activity: true };
deck.folded = (() => {
  try { return JSON.parse(localStorage.getItem('deck.folded')) || { ...FOLDED_AT_FIRST }; } catch { return { ...FOLDED_AT_FIRST }; }
})();

function foldable(panel, key, summary) {
  const folded = !!deck.folded[key];
  panel.classList.add('foldable');
  panel.classList.toggle('folded', folded);
  const head = panel.querySelector('.hud-head');
  head.title = folded ? 'Show more' : 'Show less';
  head.onclick = (e) => {
    e.stopPropagation();
    deck.folded[key] = !deck.folded[key];
    localStorage.setItem('deck.folded', JSON.stringify(deck.folded));
    foldable(panel, key, summary);
  };
  let sum = head.querySelector('.hud-sum');
  if (!sum) {
    sum = h('span.hud-sum');
    head.firstChild.after(sum);
  }
  sum.textContent = summary || '';
  sum.title = summary || '';
  return panel;
}

function deckShell() {
  if (deck.shell) return deck.shell;
  const s = {};
  s.clock = h('div.clock');
  // Settings: a gear by the clock, not a module in the bar.
  s.gear = h('button.gear', { title: 'Settings', ariaLabel: 'Settings', onclick: () => go(ui.view === 'settings' ? 'deck' : 'settings') },
    svg('svg', { viewBox: '0 0 24 24', 'aria-hidden': 'true' },
      svg('path', { d: 'M12 8.6a3.4 3.4 0 1 0 0 6.8 3.4 3.4 0 0 0 0-6.8z', fill: 'none', stroke: 'currentColor', 'stroke-width': 1.7 }),
      svg('path', { d: 'M19.4 13.5a7.6 7.6 0 0 0 0-3l2-1.6-2-3.4-2.4 1a7.5 7.5 0 0 0-2.6-1.5L14 2.5h-4l-.4 2.5A7.5 7.5 0 0 0 7 6.5l-2.4-1-2 3.4 2 1.6a7.6 7.6 0 0 0 0 3l-2 1.6 2 3.4 2.4-1a7.5 7.5 0 0 0 2.6 1.5l.4 2.5h4l.4-2.5a7.5 7.5 0 0 0 2.6-1.5l2.4 1 2-3.4z', fill: 'none', stroke: 'currentColor', 'stroke-width': 1.7, 'stroke-linejoin': 'round' })));
  s.date = h('div.clock-date');
  s.nav = h('nav.deck-nav', { ariaLabel: 'Deck modules' });
  s.modes = h('div.modes', { role: 'group', ariaLabel: 'Mode' });
  s.status = h('span.deck-status', {}, 'SK-01 · ONLINE');
  s.left = h('div.deck-side.left');
  s.ops = h('div');
  s.systems = h('div');
  s.activity = h('div');
  s.inbox = h('div');
  s.limits = h('div');
  s.alerts = h('div');
  s.alertsPanel = hudPanel('', 'Air raid · Poltava district', null, s.alerts);
  s.inboxPanel = hudPanel('', 'Inbox', null, s.inbox);
  s.opsPanel = hudPanel('', 'Operations · Claude Code', null, s.ops);
  s.limitsPanel = hudPanel('', 'Limits', null, s.limits);
  s.systemsPanel = hudPanel('', 'Systems', null, s.systems);
  s.activityPanel = hudPanel('grow-panel', 'Activity', null, s.activity);
  s.core = coreElement();
  s.caption = h('div.core-caption');
  s.home = h('div.home');
  s.module = h('div.module');
  s.center = h('div.deck-center', {}, h('div.core-wrap', {}, s.core, s.caption), s.home, s.module);
  s.mini = coreElement('mini');
  s.input = h('input.command', {
    placeholder: 'Type a command, or hold the voice key and speak',
    autocomplete: 'off', spellcheck: false, ariaLabel: 'Command',
    onkeydown: (e) => {
      if (e.key !== 'Enter' || !s.input.value.trim()) return;
      askAssistant(s.input.value);
      s.input.value = '';
      if (!HOME_VIEWS.includes(ui.view)) go('deck');
    },
  });
  s.hint = h('span.cmd-hint');
  s.overlay = h('div.overlay-slot');
  s.root = h('div.deck', { onmousemove: coreTilt },
    h('header.topbar', {},
      h('div.brand', {}, h('span.brand-name', {}, 'SIDEKICK'), s.status),
      s.modes,
      h('div.topline'),
      s.nav,
      s.gear,
      h('div.clock-box', {}, s.clock, s.date)),
    h('div.deck-body', {}, s.left, s.center,
      h('div.deck-side.right', {},
        s.alertsPanel, s.inboxPanel, s.opsPanel, s.limitsPanel, s.systemsPanel, s.activityPanel)),
    h('footer.cmdbar', {}, s.mini, h('span.prompt', { ariaHidden: 'true' }, '›'), s.input, s.hint,
      h('button.hud-btn', { onclick: () => invoke('stop_all'), title: 'Stop speaking, the request under way and the protocol running (or say “stop”)' }, 'Stop'),
      h('button.hud-btn', { onclick: () => invoke('new_conversation'), title: 'Start a new conversation' }, 'New'),
      h('button.hud-btn', { onclick: () => invoke('deactivate'), title: 'Hide Sidekick to the tray (it goes on listening and reminding)' }, 'Hide')),
    s.overlay);
  deck.shell = s;
  return s;
}

// The whole deck, from the latest snapshot. `module`: the open view's elements, or null at home.
function drawDeck(module) {
  const s = deckShell();
  if (root.firstChild !== s.root) root.replaceChildren(s.root);
  const home = HOME_VIEWS.includes(ui.view);
  s.root.classList.toggle('module-open', !home);
  paintNav();
  paintModes();
  paintLeft();
  if (home) {
    paintHome();
    s.module.replaceChildren();
  } else {
    s.home.replaceChildren();
    s.module.replaceChildren(...module.filter(Boolean));
  }
  paintActivity();
  paintInbox();
  paintCore();
  paintStatus();
  paintClock();
  const s2 = ui.snap.settings;
  s.hint.textContent = s2.voice
    ? `Hold ${hotkeyLabel(s2.voice_hotkey)}${s2.wake_word ? ' or say “Jarvis”' : ''}`
    : 'Voice is off';
  s.overlay.replaceChildren(...[moveMenu()].filter(Boolean));
}

function paintNav() {
  const s = deck.shell;
  const current = ui.view === 'start' ? 'deck' : ['edit', 'quick', 'ai'].includes(ui.view) ? 'tasks' : ui.view;
  s.nav.replaceChildren(...DECK_NAV.map(([view, text]) => h(`button.nav${current === view ? '.on' : ''}${view === 'meeting' && meeting.status.running ? '.live' : ''}`,
    { onclick: () => go(view), ariaCurrent: current === view ? 'page' : 'false' }, text)));
  s.gear.classList.toggle('on', current === 'settings');
}

// Work, Focus, Meeting, Off duty: how much Sidekick shows and interrupts (protocols.rs).
function paintModes() {
  const s = deck.shell;
  const m = ui.snap.mode || { mode: 'work' };
  // The Core and the deck take the mode's colour (an authorization or an alert still wins).
  for (const cls of [...s.root.classList]) if (cls.startsWith('mode-')) s.root.classList.remove(cls);
  s.root.classList.add(`mode-${m.mode}`);
  const left = m.mode === 'focus' && m.focus_until
    ? Math.max(0, Math.round((new Date(m.focus_until.replace(' ', 'T')) - Date.now()) / 60_000)) : null;
  s.modes.replaceChildren(...[['work', 'Work'], ['focus', 'Focus'], ['mix', 'Mix'], ['chill', 'Chill'], ['meeting', 'Meeting'], ['off', 'Off']].map(([mode, text]) =>
    h(`button.mode${m.mode === mode ? '.on' : ''}.mode-${mode}`, {
      ariaPressed: String(m.mode === mode),
      title: {
        work: 'Everything shown', focus: '50 minutes: the HUD dims and reminders wait',
        mix: 'Work and evening together: opens Steam and Discord, keeps work open', chill: 'After work: closes the work apps, opens Steam and Discord',
        meeting: 'Subtitles and the Core', off: 'Off duty: the clock and what is due now',
      }[mode],
      // Chill and Mix open the evening apps (and Chill closes work): their protocols do that.
      onclick: () => (['chill', 'mix'].includes(mode)
        ? call('run_protocol', { id: mode }) : call('set_mode', { mode })).catch(console.error),
    }, mode === 'focus' && left !== null ? `Focus ${left}m` : text)));
}

function paintClock() {
  const s = deck.shell;
  if (!s) return;
  const now = new Date();
  s.clock.textContent = clockText(now);
  s.date.textContent = now.toLocaleDateString('en-GB', { weekday: 'short', day: 'numeric', month: 'short', year: 'numeric' });
}

// Left column: today's missions, the day's timeline, memory.
function paintLeft() {
  const s = deck.shell;
  const tasks = ui.snap.today_tasks;
  const open = tasks.filter((t) => !t.done).sort((a, b) => Number(b.started) - Number(a.started));
  const done = tasks.filter((t) => t.done);
  const shown = [...open, ...done].slice(0, 5);
  const mission = (t) => h(`div.mission${t.done ? '.done' : t.started ? '.live' : ''}`, {},
    h('button.mission-check', {
      title: t.done ? 'Reopen' : 'Mark done', ariaLabel: t.done ? `Reopen ${t.title}` : `Mark ${t.title} done`,
      onclick: act(() => call('set_done', { id: t.id, done: !t.done })),
    }),
    h('button.mission-title', { title: t.body || t.title, onclick: () => { ui.editing = t; ui.view = 'edit'; draw(); } },
      h('span.mission-name', {}, t.title),
      h('span.mission-meta', {}, [t.done ? 'Done' : t.started ? 'In progress' : 'Queued', projectLabel(t.project_id)].filter(Boolean).join(' · '))));
  const missions = hudPanel('', 'Missions · today', `${done.length} / ${tasks.length}`,
    h('div.missions', {}, shown.map(mission),
      !tasks.length && h('span.hud-empty', {}, 'No missions today. Type one below, or say “add a task…”.'),
      tasks.length > shown.length && h('button.hud-link', { onclick: () => go('tasks') }, `+ ${tasks.length - shown.length} more`)));
  const next = open[0];
  foldable(missions, 'missions', next ? `${next.started ? '▶ ' : ''}${next.title}` : tasks.length ? 'All done' : 'None today');
  s.left.replaceChildren(missions, protocolsPanel(), timelinePanel(), memoryPanel());
}

// The protocols: a button each, or the steps of the one running (and for a while after it ends).
function protocolsPanel() {
  const p = ui.snap.protocol;
  const recent = p && (p.running || Date.now() - (deck.protocolEndedAt ||= Date.now()) < PROTOCOL_SHOWN_MS);
  if (p?.running) deck.protocolEndedAt = 0;
  if (recent) {
    if (!p.running) setTimeout(() => ui.snap && deck.shell && paintLeft(), PROTOCOL_SHOWN_MS + 100);
    return hudPanel(`protocol-run${p.failed ? '.failed' : ''}`, `Protocol · ${p.name}`,
      p.running ? 'Running' : p.stopped ? 'Stopped' : p.failed ? 'Failed' : 'Done',
      h('div.proto-steps', {}, p.steps.map((st) => h(`div.proto-step.${st.state}`, {},
        h('span.proto-mark'), h('span.proto-label', {}, st.label), st.note && h('span.proto-note', { title: st.note }, st.note)))),
      p.running && h('button.proto-btn.proto-stop', { onclick: () => call('stop_all').catch(console.error), title: 'Or say “stop”' }, 'Stop protocol'));
  }
  const all = ui.snap.protocols || [];
  return foldable(hudPanel('', 'Protocols', null, h('div.proto-grid', {}, all.map((pr) =>
    h('button.proto-btn', { title: pr.about, onclick: () => call('run_protocol', { id: pr.id }).catch(console.error) }, pr.name)))),
  'protocols', all.map((pr) => pr.name).join(' · '));
}

function timelinePanel() {
  const c = deck.calendar;
  const today = ui.snap.today;
  if (!c || c.day !== today || Date.now() - c.at > CALENDAR_EVERY_MS) loadCalendar(today);
  const events = (c?.events || []).filter((e) => !e.all_day);
  const now = new Date();
  const dayStart = new Date(`${today}T00:00:00`);
  const pos = (d) => `${Math.min(100, Math.max(0, ((d - dayStart) / 864e5) * 100))}%`;
  const bar = h('div.timeline', {},
    h('div.tl-axis'),
    events.map((e) => {
      const start = new Date(e.start);
      const end = new Date(e.end);
      const block = h(`div.tl-event${end < now ? '.past' : start <= now ? '.now' : ''}`, { title: `${clockText(start)}–${clockText(end)} ${e.title}` });
      block.style.left = pos(start);
      block.style.width = `max(3px, calc(${pos(end)} - ${pos(start)}))`;
      return block;
    }),
    (() => { const n = h('div.tl-now'); n.style.left = pos(now); return n; })());
  const ticks = h('div.tl-ticks', {}, ['00', '06', '12', '18', '24'].map((t) => h('span', {}, t)));
  const next = events.filter((e) => new Date(e.end) > now).slice(0, 3);
  const allDay = (c?.events || []).filter((e) => e.all_day);
  const list = h('div.tl-list', {},
    allDay.map((e) => h('div.tl-item', {}, h('span.tl-time', {}, 'All day'), h('span.tl-title', {}, e.title))),
    next.map((e) => {
      const start = new Date(e.start);
      const live = start <= now;
      return h(`div.tl-item${live ? '.live' : ''}`, {},
        h('span.tl-time', {}, clockText(start)),
        h('span.tl-title', { title: e.location || e.title }, e.title),
        h('span.tl-until', {}, live ? 'now' : until(start)));
    }),
    c?.error && h('span.hud-empty', {}, c.error),
    c && !c.error && !next.length && !allDay.length && h('span.hud-empty', {}, 'Nothing else on the calendar today.'),
    !c && h('span.hud-empty', {}, 'Reading the calendar…'));
  const panel = hudPanel('', 'Timeline · 24 h', clockText(now), bar, ticks, list);
  panel.classList.add('clickable');
  panel.title = 'Open the calendar';
  panel.onclick = () => go('calendar');
  const first = next[0];
  return foldable(panel, 'timeline', first
    ? `${clockText(new Date(first.start))} ${first.title} · ${new Date(first.start) <= now ? 'now' : until(new Date(first.start))}`
    : c?.error ? 'Calendar unavailable' : 'Nothing else today');
}

let calendarLoading = false;
function loadCalendar(day) {
  if (calendarLoading) return;
  calendarLoading = true;
  invoke('calendar_day', { day })
    .then((events) => (deck.calendar = { at: Date.now(), day, events, error: null }),
      (e) => (deck.calendar = { at: Date.now(), day, events: [], error: String(e) }))
    .finally(() => { calendarLoading = false; if (CONTROL && ui.snap) paintLeft(); });
}

function memoryPanel() {
  const when = (due) => {
    const [d, t] = due.split(' ');
    return d === ui.snap.today ? t : `${dayShort(d)} ${t}`;
  };
  const reminders = ui.snap.reminders.slice(0, 3);
  const notes = ui.snap.notes.slice(0, 3);
  const soon = reminders[0];
  return foldable(hudPanel('', 'Memory', `${ui.snap.notes.length} notes`,
    h('div.memory', {},
      reminders.map((r) => h('div.mem.reminder', {}, h('span.mem-when', {}, when(r.due)), h('span.mem-text', {}, r.text))),
      notes.map((n) => h('button.mem.note', { onclick: () => go('notes'), title: n.body || n.title }, h('span.mem-text', {}, n.title))),
      !reminders.length && !notes.length && h('span.hud-empty', {}, 'Nothing kept yet. Say “note that…” or “remind me…”.'))),
  'memory', soon ? `${when(soon.due)} ${soon.text}` : `${plural(ui.snap.reminders.length, 'reminder', 'reminders')}`);
}

// The centre at home: what the Core is doing, the latest exchange, a question to answer, or the greeting.
function paintHome() {
  const s = deck.shell;
  const a = ui.snap.assistant;
  const state = coreState();
  const turns = a.turns;
  const last = turns.at(-1);
  const asked = last?.me ? last : turns.at(-2)?.me ? turns.at(-2) : null;
  const reply = last && !last.me ? last : null;
  const parts = [];
  // The start protocol gives way as soon as the assistant does something (a protocol, a request):
  // otherwise its reply would never show.
  if (ui.view === 'start' && state !== 'idle' && state !== 'alert') ui.view = 'deck';
  if (ui.view === 'start') {
    parts.push(startProtocol());
  } else if (state === 'authorize') {
    parts.push(authorizeCard(a.confirm));
  } else if (state === 'listening') {
    parts.push(h('div.heard', {}, a.listening || '…'));
  } else if (state === 'thinking') {
    if (asked) parts.push(h('div.asked', {}, asked.text));
    parts.push(h('div.steps-live', {}, a.steps.length ? a.steps.map((st, i) => h(`div${i === a.steps.length - 1 ? '.current' : ''}`, {}, st)) : h('div.current', {}, 'Thinking')));
  } else if (reply) {
    if (asked) parts.push(h('div.asked', {}, asked.text));
    // A long reply reads better left-aligned and a size smaller.
    const long = reply.text.length > 240;
    parts.push(h(`div.reply${reply.error ? '.error' : ''}${long ? '.long' : ''}`, {},
      h('div.reply-en', { lang: 'en' }, reply.text),
      reply.uk && h('div.reply-uk', { lang: 'uk' }, reply.uk)));
  } else {
    parts.push(h('div.reply', {}, h('div.reply-en', {}, `${greeting()}. ${briefing()}`)));
  }
  s.home.replaceChildren(...parts);
  s.home.scrollTop = 0;
}

// One line on the day: open missions and the next event.
function briefing() {
  const open = ui.snap.today_tasks.filter((t) => !t.done);
  const live = open.filter((t) => t.started).length;
  const parts = [open.length
    ? `${plural(open.length, 'mission', 'missions')} open${live ? `, ${live} in progress` : ''}.`
    : 'No open missions today.'];
  const now = new Date();
  const next = (deck.calendar?.events || []).find((e) => !e.all_day && new Date(e.start) > now);
  if (next) parts.push(`${next.title} ${until(new Date(next.start))}.`);
  return parts.join(' ');
}

function authorizeCard(question) {
  const [head, ...detail] = question.split('\n');
  return h('div.authorize', {},
    h('div.auth-head', {}, head),
    detail.length > 0 && h('pre.auth-detail', {}, detail.join('\n')),
    h('div.auth-actions', {},
      h('span.auth-hint', {}, 'Say “yes” or “no”, or choose'),
      h('button.hud-btn.amber', { onclick: () => invoke('answer_assistant', { yes: false }) }, 'No'),
      h('button.hud-btn.amber.solid', { onclick: () => invoke('answer_assistant', { yes: true }), 'data-focus': '' }, 'Yes, go ahead')));
}

// At launch: the morning protocol.
function startProtocol() {
  const apps = ui.snap.settings.work_apps;
  const next = () => { ui.day = ui.snap.today; go('deck'); };
  const startWork = async () => {
    if (!apps.length) {
      toast('Add work apps first', true);
      return go('settings');
    }
    await work('start_work', 'Opening…');
    next();
  };
  return h('div.protocol', {},
    h('div.reply-en', {}, `${greeting()}. ${briefing()}`),
    h('div.proto-sub', {}, dayLong(ui.snap.today)),
    h('div.proto-actions', {},
      h('button.hud-btn.solid', { onclick: startWork, disabled: !!ui.work, 'data-focus': '' }, ui.work ? 'Opening…' : 'Start work'),
      h('button.hud-btn', { onclick: next, disabled: !!ui.work }, 'Continue'),
      h('button.hud-btn.quiet', { onclick: () => invoke('quit') }, 'Close Sidekick')),
    h('div.proto-sub', {}, apps.length ? `Start work opens ${apps.map((a) => a.name).join(', ')}.` : 'Work apps are set in Settings → Apps.'));
}

function paintCore() {
  const s = deck.shell;
  if (!s) return;
  const state = coreState();
  for (const cls of [...s.root.classList]) if (cls.startsWith('state-')) s.root.classList.remove(cls);
  s.root.classList.add(`state-${state}`);
  const a = ui.snap.assistant;
  s.caption.textContent = state === 'working' && a.steps.length ? a.steps.at(-1) : STATE_LABEL[state];
  s.mini.title = STATE_LABEL[state];
  // Each new step flashes the rings and sets off signals (coreSphere).
  const steps = a.busy ? a.steps.length : 0;
  if (steps > (deck.steps || 0)) {
    s.core.stepAt = Date.now();
  }
  deck.steps = steps;
}

// A task suggested from mail: what it is, where it came from, Add or Dismiss.
function suggestionCard(m, full) {
  return h('div.suggestion', {},
    h('div.sug-title', { title: m.task_body }, m.task_title),
    h('div.sug-from.clip', { title: `${m.sender} — ${m.subject}` }, `${m.sender.replace(/\s*<.*>$/, '')} · ${m.subject}`),
    full && m.task_body && h('div.muted', { style: 'white-space:pre-wrap' }, m.task_body),
    h('div.row', {},
      h('button.hud-btn.ok', { onclick: act(async () => { await call('accept_suggestion', { id: m.id }); toast('Added to today’s missions', true); }) }, 'Add'),
      h('button.hud-btn', { onclick: act(() => call('dismiss_suggestion', { id: m.id })) }, 'Dismiss'),
      full && h('button.hud-btn', { onclick: act(() => call('open_link', { url: m.url })) }, 'Open mail')));
}

// Right column: tasks suggested from mail, and the Jira count. Hidden until something is set up.
function paintInbox() {
  const s = deck.shell;
  const inbox = ui.snap.inbox;
  const set = inbox.status.jira || inbox.status.gmail || inbox.status.outlook || inbox.suggestions.length || inbox.issues.length;
  s.inboxPanel.style.display = set ? '' : 'none';
  if (!set) return;
  const head = s.inboxPanel.querySelector('.hud-head');
  const figure = inbox.suggestions.length ? `${inbox.suggestions.length} to check` : '';
  head.replaceChildren(h('span.hud-label', {}, 'Inbox'), figure && h('span.hud-figure.warn', {}, figure));
  foldable(s.inboxPanel, 'inbox', [inbox.suggestions.length ? `${inbox.suggestions.length} to check` : 'Nothing to check',
    inbox.status.unread ? `${inbox.status.unread} unread` : '', inbox.status.jira ? `Jira ${inbox.status.jira}` : ''].filter(Boolean).join(' · '));
  s.inbox.replaceChildren(h('div.inbox-home', {},
    inbox.suggestions.slice(0, 2).map((m) => suggestionCard(m, false)),
    inbox.suggestions.length > 2 && h('button.ghost.small', { onclick: () => { ui.inboxTab = 'suggested'; go('inbox'); } }, `+${inbox.suggestions.length - 2} more`),
    h('button.inbox-line', { onclick: () => { ui.inboxTab = 'jira'; go('inbox'); } },
      h('span', {}, 'Jira'), h('span.mono', {}, inbox.status.jira || 'not set up')),
    !inbox.suggestions.length && h('span.hud-empty', {}, 'No mail to turn into tasks.')));
}

function paintActivity() {
  const s = deck.shell;
  const a = ui.snap.assistant;
  const steps = [...a.turns.flatMap((t) => (t.me ? [] : t.steps)), ...(a.busy ? a.steps : [])].slice(-9).reverse();
  foldable(s.activityPanel, 'activity', steps[0] || 'No actions yet');
  s.activity.replaceChildren(h('div.activity', {},
    steps.map((st, i) => h(`div.act-line${i === 0 && a.busy ? '.live' : ''}`, {}, st)),
    !steps.length && h('span.hud-empty', {}, 'Actions the assistant takes are listed here.')));
}

// Right column: Claude Code and the PC, from deck_status.
function paintStatus() {
  const s = deck.shell;
  if (!s) return;
  const st = deck.status;
  const ops = st?.operations || [];
  const liveOp = ops.find((o) => o.last_active && Date.now() - new Date(o.last_active) < 3 * 60_000);
  foldable(s.opsPanel, 'ops', liveOp ? `${liveOp.name} · active now` : ops.length ? `${plural(ops.length, 'project', 'projects')} today` : st ? 'No work today yet' : '');
  s.ops.replaceChildren(h('div.ops', {},
    ops.slice(0, 5).map((o) => {
      const recent = o.last_active && Date.now() - new Date(o.last_active) < 3 * 60_000;
      return h(`div.op${recent ? '.live' : ''}`, { title: o.path },
        h('div.op-row', {}, h('span.op-name', {}, o.name),
          h('span.op-state', {}, recent ? 'Active now' : o.last_active ? ago(o.last_active) : '')),
        o.last_request && h('div.op-req', { title: o.last_request }, o.last_request),
        h('div.op-meta', {}, `${plural(o.requests, 'request', 'requests')}${o.active_minutes ? ` · ${duration(o.active_minutes)}` : ''}`));
    }),
    !st && h('span.hud-empty', {}, 'Reading Claude Code…'),
    st && !ops.length && h('span.hud-empty', {}, 'No Claude Code work today yet.')));
  const meter = (label, value, text) => {
    const fill = h('div.meter-fill');
    fill.style.width = `${value ?? 0}%`;
    return h(`div.meter${value >= 85 ? '.hot' : ''}`, {}, h('span.meter-label', {}, label),
      h('div.meter-track', {}, fill), h('span.meter-value', {}, value === null || value === undefined ? '—' : text ?? `${value}%`));
  };
  const g = st?.gpu;
  const vram = g ? Math.round((100 * g.memory_used_mb) / g.memory_total_mb) : null;
  const v = ui.snap.voice;
  const set = ui.snap.settings;
  const voice = !set.voice ? 'Off' : v.error ? 'Error' : v.ready ? (set.wake_word ? 'Wake word' : 'Push to talk') : 'Starting';
  const pct = (v) => (v === null || v === undefined ? '—' : `${Math.round(v)}%`);
  foldable(s.systemsPanel, 'systems', st ? `CPU ${pct(st.cpu)} · RAM ${pct(st.memory)} · GPU ${pct(g?.load)}` : '');
  s.systems.replaceChildren(h('div.meters', {},
    meter('CPU', st?.cpu),
    meter('RAM', st?.memory),
    meter('GPU', g?.load),
    meter('VRAM', vram, g ? `${(g.memory_used_mb / 1024).toFixed(1)} GB` : undefined),
    h('div.sys-line', {}, h('span.meter-label', {}, 'Voice'), h(`span.sys-value${v.error ? '.bad' : ''}`, { title: v.note }, voice)),
    h('div.sys-line', {}, h('span.meter-label', {}, 'Meeting'),
      h(`span.sys-value${meeting.status.running ? '.on' : ''}`, {}, meeting.status.running ? 'Live subtitles' : 'Off'))));
  if (st) { paintLimits(st.limits, meter); paintAlerts(st.alerts); }
}

// Air raid alerts in Poltava region (two public feeds, every 30 seconds).
function paintAlerts(a) {
  const s = deck.shell;
  const on = a.active === true;
  const caution = !on && a.districts.some((d) => d.level === 'Yellow');
  s.alertsPanel.classList.toggle('air-on', on);
  const mins = (m) => (m < 60 ? `${m} min` : `${Math.floor(m / 60)} h ${two(m % 60)} min`);
  const since = a.since ? new Date(a.since) : null;
  const lasted = (al) => Math.max(0, Math.round(((al.end ? new Date(al.end) : new Date()) - new Date(al.start)) / 60_000));
  const total = a.today.reduce((n, al) => n + lasted(al), 0);
  const head = s.alertsPanel.querySelector('.hud-head');
  head.replaceChildren(h('span.hud-label', {}, `Air raid · ${a.region}`),
    a.active !== null && h(`span.hud-figure${on ? '.alarm' : ''}`, {}, on ? 'ALERT' : caution ? 'Yellow' : 'Clear'));
  foldable(s.alertsPanel, 'alerts', a.active === null ? '' : `${a.today.length ? `${a.today.length} today` : 'None today'}${a.districts.length ? ` · ${a.districts.map((d) => d.name).join(', ')}` : ''}`);
  s.alerts.replaceChildren(h('div.air', {},
    a.active === null && h('span.hud-empty', {}, a.error || 'Checking the alert feeds…'),
    a.active !== null && h(`div.air-state${on ? '.on' : caution ? '.caution' : ''}`, {},
      h('b', {}, on ? 'Air raid alert' : caution ? 'Yellow alert' : 'No alert'),
      since && h('span.dim', {}, `${on ? 'since' : 'all clear since'} ${clockText(since)}${since.toDateString() === new Date().toDateString() ? '' : ` ${since.toLocaleDateString('en', { day: 'numeric', month: 'short' })}`}` +
        (on ? ` · ${mins(Math.max(0, Math.round((Date.now() - since) / 60_000)))}` : ''))),
    a.districts.map((d) => h(`div.air-district${d.level === 'Red' ? '.red' : ''}`, {}, h('span', {}, d.name), h('span.dim', {}, `${d.level === 'Red' ? '' : 'Yellow · '}${d.threats.join(', ')}`))),
    h('div.sys-line', {}, h('span.meter-label', {}, 'Today'),
      h('span.sys-value', {}, a.today.length ? `${a.today.length} alert${a.today.length > 1 ? 's' : ''} · ${mins(total)}` : 'No alerts')),
    a.error && a.active !== null && h('span.hud-empty', {}, a.error)));
}

// Claude Code's plan limits (through its status line) and the API's, from Sidekick's own requests.
function paintLimits(l, meter) {
  const now = new Date();
  const resets = (iso) => {
    const d = new Date(iso);
    const sameDay = d.toDateString() === now.toDateString();
    return sameDay ? `resets ${clockText(d)}` : `resets ${d.toLocaleDateString('en', { weekday: 'short' })} ${clockText(d)}`;
  };
  // A window whose reset has passed since Claude Code last said is empty again.
  const win = (label, w) => {
    if (!w) return null;
    const over = new Date(w.resets_at) <= now;
    const used = over ? 0 : Math.round(w.used_percentage);
    return h('div.limit', { title: over ? 'Reset since Claude Code last reported' : resets(w.resets_at) },
      meter(label, used), h('span.limit-note', {}, over ? 'reset' : resets(w.resets_at)));
  };
  const c = l.claude;
  const short = (n) => (n >= 1e6 ? `${+(n / 1e6).toFixed(1)}M` : n >= 1e3 ? `${Math.round(n / 1e3)}k` : String(n));
  const bucket = (label, b) => {
    if (!b || !b.limit || b.remaining === null || b.remaining === undefined) return null;
    const used = Math.round((100 * (b.limit - b.remaining)) / b.limit);
    const row = meter(label, used, short(b.remaining));
    row.title = `${b.remaining.toLocaleString('en')} of ${b.limit.toLocaleString('en')} left a minute${b.reset ? `; full again at ${clockText(new Date(b.reset))}` : ''}`;
    return row;
  };
  const a = l.api;
  const t = l.today;
  const usedNow = (w) => (w && new Date(w.resets_at) > now ? `${Math.round(w.used_percentage)}%` : '0%');
  foldable(deck.shell.limitsPanel, 'limits', c ? `5 h ${usedNow(c.five_hour)} · week ${usedNow(c.seven_day)}` : t.requests ? `API ${t.requests} req today` : 'Not connected');
  deck.shell.limits.replaceChildren(h('div.meters', {},
    h('div.limit-head', {}, h('span', {}, 'Claude Code plan'), c && h('span.dim', {}, ago(c.at))),
    c && win('5 h', c.five_hour),
    c && win('Week', c.seven_day),
    !c && l.connected && h('span.hud-empty', {}, 'Shows after Claude Code\'s next reply (Pro, Max or Ultra plans).'),
    !l.connected && h('div.limit-connect', {},
      h('span.hud-empty', {}, 'Claude Code gives its limits to its status line.'),
      h('button.hud-btn.small', {
        title: 'Makes Sidekick Claude Code\'s status line (your current one keeps showing; Settings → Connections → Limits undoes it)',
        onclick: () => invoke('connect_claude_limits').then(() => toast('Connected: limits show after Claude Code\'s next reply', true), (e) => toast(String(e))),
      }, 'Connect')),
    h('div.limit-head', {}, h('span', {}, 'Claude API · left'), a && h('span.dim', {}, ago(a.at))),
    a && bucket('Requests', a.requests),
    a && bucket('Input', a.input_tokens),
    a && bucket('Output', a.output_tokens),
    a && !a.requests.limit && !a.input_tokens.limit && h('span.hud-empty', {}, 'This sign-in reports no rate limits.'),
    !a && h('span.hud-empty', {}, 'Limits show after Sidekick\'s next request to Claude.'),
    h('div.sys-line', {}, h('span.meter-label', {}, 'Today'),
      h('span.sys-value', {}, t.requests ? `${t.requests} req · ${short(t.input_tokens)} in · ${short(t.output_tokens)} out` : 'No requests'))));
}

// While the deck is open: readings each second, and the clock.
function deckPolling(on) {
  clearInterval(deck.polling);
  deck.polling = null;
  if (!on) return;
  const tick = async () => {
    paintClock();
    try {
      deck.status = await invoke('deck_status');
    } catch (e) {
      console.error(e);
      return;
    }
    if (ui.snap && deck.shell) { paintStatus(); paintCore(); }
  };
  tick();
  deck.polling = setInterval(tick, 1000);
}

// The deck plays its start-up each time it is summoned.
function deckBoot() {
  const s = deck.shell;
  if (!s) return;
  s.root.classList.remove('boot');
  void s.root.offsetWidth; // restart the animation
  s.root.classList.add('boot');
}
