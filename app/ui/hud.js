'use strict';
// The Ambient HUD: the `tasks` window, a see-through, click-through column docked to a corner of one
// monitor (window.rs, `place_hud`). It holds a few pods, each shown only while it matters:
// - status, always: the Jarvis core, the mode, unread mail, the air raid icon for Poltava district;
// - the assistant: listening, working, a question, or its latest reply for a while;
// - a protocol while it runs, and for a moment after;
// - reminders due within the hour;
// - new mail, for a minute after it comes in (not in focus, a meeting or off duty).
// No missions and no clock: those are on the deck.
// Loaded before main.js and used by it, like deck.js.

// A finished protocol stays on the HUD this long.
const PROTOCOL_SHOWN_MS = 30_000;
// Reminders due within this time get a pod.
const REMINDER_AHEAD_MS = 60 * 60_000;

const hud = { protocolDoneAt: 0 };

function hudState() {
  const a = ui.snap.assistant;
  if (a.confirm) return 'authorize';
  if (a.listening !== null && a.listening !== undefined) return 'listening';
  if (a.busy) return 'thinking';
  return 'idle';
}

const MODE_LABEL = { work: 'Work', focus: 'Focus', mix: 'Mix', chill: 'Chill', meeting: 'Meeting', off: 'Off duty' };

function hudPod(cls, ...children) {
  return h(`section.pod${cls ? `.${cls}` : ''}`, {}, ...children);
}

// The always-there block: the Jarvis core, the mode, and the air raid state of Poltava district.
function statusPod() {
  const mode = ui.snap.mode?.mode || 'work';
  const focusLeft = mode === 'focus' && ui.snap.mode.focus_until
    ? Math.max(0, Math.round((new Date(ui.snap.mode.focus_until.replace(' ', 'T')) - new Date()) / 60_000)) : null;
  return hudPod(`status.compact.state-${hudState()}`,
    coreElement('hud'),
    h(`span.pod-mode.mode-${mode}`, {}, focusLeft !== null ? `Focus · ${focusLeft} min` : MODE_LABEL[mode] || mode),
    mailIcon(),
    airIcon());
}

// Unread mail: an envelope with the count, only while there is some.
function mailIcon() {
  const n = ui.snap.inbox?.status.unread || 0;
  if (!n) return null;
  return h('span.mail-icon', { 'aria-label': `${n} unread` },
    svg('svg', { viewBox: '0 0 24 24', 'aria-hidden': 'true' },
      svg('rect', { x: 2.5, y: 5, width: 19, height: 14, rx: 2.5, fill: 'none', stroke: 'currentColor', 'stroke-width': 1.8 }),
      svg('path', { d: 'M3.5 6.5l8.5 6.5 8.5-6.5', fill: 'none', stroke: 'currentColor', 'stroke-width': 1.8, 'stroke-linejoin': 'round' })),
    h('span.mail-count', {}, n > 99 ? '99+' : String(n)));
}

// A notice for a minute after new mail comes in: who and what (the deck's Inbox has the rest).
const MAIL_SHOWN_MS = 60_000;
function newMailPod() {
  const st = ui.snap.inbox?.status;
  if (!st?.arrived?.length || Date.now() - st.arrived_at > MAIL_SHOWN_MS) return null;
  setTimeout(() => ui.snap && draw(), MAIL_SHOWN_MS - (Date.now() - st.arrived_at) + 100);
  return hudPod('new-mail', h('div.pod-label', {}, st.arrived.length > 1 ? `New mail · ${st.arrived.length}` : 'New mail'),
    st.arrived.slice(0, 3).map((m) => h('div.pod-mission', {}, h('span.pod-mark'),
      h('span.pod-text', {}, m.subject || '(no subject)'), h('span.pod-project', {}, m.sender))));
}

// A shield: green with a tick, no alert; yellow with "!", a lesser danger; red with a missile, the
// siren (it pulses); grey and empty, the feed not read yet.
function airIcon() {
  const a = ui.snap.alerts;
  const level = !a || a.active === null ? 'unknown' : a.active ? 'red'
    : a.districts.some((d) => d.level === 'Yellow') ? 'yellow' : 'green';
  const line = (d) => svg('path', { d, fill: 'none', stroke: 'currentColor', 'stroke-width': 1.9, 'stroke-linecap': 'round', 'stroke-linejoin': 'round' });
  const sign = {
    green: [line('M8.4 12.3l2.5 2.5 4.8-5.1')],
    yellow: [line('M12 7.6v5.2'), svg('circle', { cx: 12, cy: 16, r: 1.15, fill: 'currentColor' })],
    red: [
      svg('path', { d: 'M12 5.6c1.7 1.5 2.5 3.5 2.5 5.8v3.3h-5v-3.3c0-2.3.8-4.3 2.5-5.8z', fill: 'currentColor' }),
      svg('path', { d: 'M9.5 12.4l-1.7 2.6v1h1.7M14.5 12.4l1.7 2.6v1h-1.7', fill: 'currentColor' }),
      line('M11 16.9l1 1.9 1-1.9'),
    ],
    unknown: [],
  }[level];
  return h(`span.air-icon.${level}`, { 'aria-label': `Air raid: ${level}` },
    svg('svg', { viewBox: '0 0 24 24', 'aria-hidden': 'true' },
      svg('path', { class: 'air-shield', d: 'M12 2.4l7.6 2.9v6.1c0 4.7-3.2 8.7-7.6 10.2-4.4-1.5-7.6-5.5-7.6-10.2V5.3z' }),
      ...sign));
}

function assistantPod() {
  const a = ui.snap.assistant;
  const state = hudState();
  if (state === 'authorize') {
    const [head, ...detail] = a.confirm.split('\n');
    return hudPod('assistant.authorize', h('div.pod-label', {}, 'Authorization required'),
      h('div.pod-say', {}, head), detail.length > 0 && h('pre.pod-detail', {}, detail.join('\n')),
      h('div.pod-hint', {}, 'Say “yes” or “no”'));
  }
  if (state === 'listening') {
    return hudPod('assistant.listening', h('div.pod-label', {}, h('span.dot.live'), 'Listening'),
      h('div.pod-say', {}, a.listening || '…'));
  }
  if (state === 'thinking') {
    return hudPod('assistant', h('div.pod-label', {}, 'Working'),
      h('div.pod-step', {}, a.steps.length ? a.steps.at(-1) : 'Thinking'));
  }
  const last = a.turns.at(-1);
  if (!last || last.me || Date.now() - ui.turnSeenAt > CARD_SHOWN_MS) return null;
  return hudPod(`assistant${last.error ? '.error' : ''}`,
    h('div.pod-say', { lang: 'en' }, last.text), last.uk && h('div.pod-uk', { lang: 'uk' }, last.uk));
}

function protocolPod() {
  const p = ui.snap.protocol;
  if (!p) return null;
  if (p.running) hud.protocolDoneAt = 0;
  else if (!hud.protocolDoneAt) {
    hud.protocolDoneAt = Date.now();
    setTimeout(() => ui.snap && draw(), PROTOCOL_SHOWN_MS + 100);
  }
  if (!p.running && Date.now() - hud.protocolDoneAt > PROTOCOL_SHOWN_MS) return null;
  return hudPod(`proto-pod${p.failed ? '.failed' : ''}`,
    h('div.pod-label', {}, `Protocol · ${p.name}${p.stopped ? ' · stopped' : ''}`),
    h('div.pod-steps', {}, p.steps.map((s) => h(`div.pod-stepline.${s.state}`, { title: s.note }, s.label,
      s.note && s.state !== 'running' && h('span.pod-note', {}, ` · ${s.note}`)))));
}

function reminderPods() {
  const now = Date.now();
  return ui.snap.reminders
    .map((r) => ({ r, at: new Date(r.due.replace(' ', 'T')) }))
    .filter(({ at }) => at - now <= REMINDER_AHEAD_MS && at - now > -5 * 60_000)
    .slice(0, 2)
    .map(({ r, at }) => hudPod('reminder', h('div.pod-label', {}, `Reminder · ${clockText(at)}`), h('div.pod-say', {}, r.text)));
}

// The page of the `tasks` window.
function hudOverlay() {
  const mode = ui.snap.mode?.mode || 'work';
  const corner = ui.snap.settings.hud_corner || 'top-right';
  document.body.dataset.corner = corner;
  document.body.dataset.mode = mode;
  const pods = [statusPod(), protocolPod(), assistantPod()];
  if (mode !== 'off') pods.push(...reminderPods());
  if (['work', 'mix', 'chill'].includes(mode)) pods.push(newMailPod());
  const shown = pods.filter(Boolean);
  // Stacked from the docked edge outwards: from the bottom, the first pod is the lowest.
  return corner.startsWith('bottom') ? shown.reverse() : shown;
}
