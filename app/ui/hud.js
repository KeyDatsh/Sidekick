'use strict';
// The Ambient HUD: the `tasks` window, a see-through, click-through column docked to a corner of one
// monitor (window.rs, `place_hud`). One small block, no text beyond the mode: the Jarvis core (its
// colour and motion tell the mode and whether the assistant listens or works), the mode, the air raid
// shield for Poltava district, and an icon for each thing waiting in Sidekick, only while it waits:
// unread mail, tasks from mail to check, a question for "yes" or "no", a reply just given, a reminder
// due within the hour. The deck has the details.
// Loaded before main.js and used by it, like deck.js.

// A finished protocol stays on the deck this long (deck.js).
const PROTOCOL_SHOWN_MS = 30_000;
// A reminder due within this time gets its icon.
const REMINDER_AHEAD_MS = 60 * 60_000;

function hudState() {
  const a = ui.snap.assistant;
  if (a.confirm) return 'authorize';
  if (a.listening !== null && a.listening !== undefined) return 'listening';
  if (a.busy) return a.steps.length ? 'working' : 'thinking';
  if (Date.now() - speech.at < (speech.beats.at(-1)?.[0] ?? -1e9) + 400) return 'speaking';
  return 'idle';
}

const MODE_LABEL = { work: 'Work', focus: 'Focus', mix: 'Mix', chill: 'Chill', meeting: 'Meeting', off: 'Off duty' };

function hudPod(cls, ...children) {
  return h(`section.pod${cls ? `.${cls}` : ''}`, {}, ...children);
}

function statusPod() {
  const mode = ui.snap.mode?.mode || 'work';
  const focusLeft = mode === 'focus' && ui.snap.mode.focus_until
    ? Math.max(0, Math.round((new Date(ui.snap.mode.focus_until.replace(' ', 'T')) - new Date()) / 60_000)) : null;
  return hudPod(`status.compact.state-${hudState()}`,
    hudCore(),
    h(`span.pod-mode.mode-${mode}`, {}, focusLeft !== null ? `Focus · ${focusLeft} min` : MODE_LABEL[mode] || mode),
    ...waitingIcons(mode),
    airIcon());
}

// The deck's core, small. Each animation is set back by the time since a fixed moment, so a redraw
// takes the motion up where it was instead of starting it again.
function hudCore() {
  const el = coreElement('hud');
  el.style.setProperty('--phase', `-${((Date.now() / 1000) % 1_000_000).toFixed(2)}s`);
  return el;
}

// An icon of strokes, with a count when there is more than one.
function hudIcon(cls, label, count, ...paths) {
  return h(`span.hud-icon.${cls}`, { 'aria-label': label },
    svg('svg', { viewBox: '0 0 24 24', 'aria-hidden': 'true' },
      ...paths.map((d) => svg('path', { d, fill: 'none', stroke: 'currentColor', 'stroke-width': 1.8, 'stroke-linecap': 'round', 'stroke-linejoin': 'round' }))),
    count > 1 && h('span.hud-count', {}, count > 99 ? '99+' : String(count)));
}

// What waits in Sidekick. Off duty keeps only the assistant's question.
function waitingIcons(mode) {
  const a = ui.snap.assistant;
  const inbox = ui.snap.inbox;
  const quiet = mode === 'off';
  const now = Date.now();
  const icons = [];
  if (a.confirm) icons.push(hudIcon('ask', 'A question: say yes or no', 0, 'M4 5h16v11H9l-4 4v-4H4z', 'M10 9.2a2 2 0 1 1 2.6 1.9c-.4.2-.6.5-.6.9v.3', 'M12 14.4v.1'));
  const last = a.turns.at(-1);
  if (!a.confirm && last && !last.me && now - ui.turnSeenAt < CARD_SHOWN_MS) {
    setTimeout(() => ui.snap && draw(), CARD_SHOWN_MS - (now - ui.turnSeenAt) + 100);
    icons.push(hudIcon(`reply${last.error ? '.error' : ''}`, 'A reply', 0, 'M4 5h16v11H9l-4 4v-4H4z', 'M8 9.5h8M8 12.5h5'));
  }
  if (quiet) return icons;
  const unread = inbox?.status.unread || 0;
  if (unread) icons.push(hudIcon('mail', `${unread} unread`, unread, 'M3 6.5A1.5 1.5 0 0 1 4.5 5h15A1.5 1.5 0 0 1 21 6.5v11a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 17.5z', 'M3.8 6.5l8.2 6.3 8.2-6.3'));
  const toCheck = inbox?.suggestions.length || 0;
  if (toCheck) icons.push(hudIcon('check', `${toCheck} tasks from mail to check`, toCheck, 'M9 6h11M9 12h11M9 18h11', 'M3.5 6l1.5 1.5L7.5 4.5', 'M3.5 12l1.5 1.5 2.5-3', 'M4 18h2'));
  const due = ui.snap.reminders.filter((r) => {
    const at = new Date(r.due.replace(' ', 'T')) - now;
    return at <= REMINDER_AHEAD_MS && at > -5 * 60_000;
  }).length;
  if (due) icons.push(hudIcon('bell', `${due} reminders due`, due, 'M6 16V11a6 6 0 0 1 12 0v5l1.5 2h-15z', 'M10 20.5a2 2 0 0 0 4 0'));
  return icons;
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

// The page of the `tasks` window: the one block.
function hudOverlay() {
  const mode = ui.snap.mode?.mode || 'work';
  document.body.dataset.corner = ui.snap.settings.hud_corner || 'top-right';
  document.body.dataset.mode = mode;
  return [statusPod()];
}
