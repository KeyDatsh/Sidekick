'use strict';
// The Ambient HUD: the `tasks` window, a see-through, click-through column docked to a corner of one
// monitor (window.rs, `place_hud`). It holds a few pods, each shown only while it matters:
// - status: the Core's state, the clock, the mode, the day's progress, the mission in progress, the next event;
// - the assistant: listening, working, a question, or its latest reply for a while;
// - a protocol while it runs, and for a moment after;
// - reminders due within the hour;
// - tasks suggested from mail, waiting to be added or dismissed (not in focus, a meeting or off duty);
// - today's missions, in work mode only.
// The mode trims it: focus keeps the status and one mission, off duty only the status and the assistant.
// Loaded before main.js and used by it, like deck.js.

// A finished protocol stays on the HUD this long.
const PROTOCOL_SHOWN_MS = 30_000;
// Reminders due within this time get a pod.
const REMINDER_AHEAD_MS = 60 * 60_000;

const hud = { calendar: null, protocolDoneAt: 0 };

// The next timed event today, read every ten minutes (the calendar is fetched over the network).
function hudNextEvent() {
  const today = ui.snap.today;
  const c = hud.calendar;
  if (!c || c.day !== today || Date.now() - c.at > CALENDAR_EVERY_MS) {
    hud.calendar = { at: Date.now(), day: today, events: c?.day === today ? c.events : [] };
    invoke('calendar_day', { day: today })
      .then((events) => { hud.calendar = { at: Date.now(), day: today, events }; draw(); })
      .catch(() => {}); // no calendar: no event line
  }
  const now = new Date();
  return (hud.calendar.events || []).filter((e) => !e.all_day && new Date(e.end) > now)
    .sort((a, b) => new Date(a.start) - new Date(b.start))[0];
}

function hudState() {
  const a = ui.snap.assistant;
  if (a.confirm) return 'authorize';
  if (a.listening !== null && a.listening !== undefined) return 'listening';
  if (a.busy) return 'thinking';
  return 'idle';
}

const MODE_LABEL = { work: 'Work', focus: 'Focus', mix: 'Mix', chill: 'Chill', meeting: 'Meeting', off: 'Off duty' };
// Modes that leave work out of sight: no mission in progress, no missions pod.
const RESTING = ['chill', 'off'];

function hudPod(cls, ...children) {
  return h(`section.pod${cls ? `.${cls}` : ''}`, {}, ...children);
}

function statusPod() {
  const mode = ui.snap.mode?.mode || 'work';
  const tasks = ui.snap.today_tasks;
  const done = tasks.filter((t) => t.done).length;
  const live = tasks.find((t) => t.started && !t.done);
  const next = mode === 'off' ? null : hudNextEvent();
  const now = new Date();
  const focusLeft = mode === 'focus' && ui.snap.mode.focus_until
    ? Math.max(0, Math.round((new Date(ui.snap.mode.focus_until.replace(' ', 'T')) - now) / 60_000)) : null;
  const ring = svg('svg', { viewBox: '0 0 48 48', 'aria-hidden': 'true', class: 'pod-ring' },
    svg('circle', { cx: 24, cy: 24, r: 19, fill: 'none', stroke: 'currentColor', 'stroke-width': 4, opacity: '.18' }),
    svg('circle', { cx: 24, cy: 24, r: 19, fill: 'none', stroke: 'currentColor', 'stroke-width': 4,
      'stroke-dasharray': `${tasks.length ? (119.4 * done) / tasks.length : 0} 119.4`, transform: 'rotate(-90 24 24)' }));
  return hudPod(`status.state-${hudState()}`,
    h('div.pod-core', {}, ring, h('span.pod-dot')),
    h('div.pod-body', {},
      h('div.pod-top', {}, h('span.pod-clock', {}, clockText(now)),
        h(`span.pod-mode.mode-${mode}`, {}, focusLeft !== null ? `Focus · ${focusLeft} min left` : MODE_LABEL[mode] || mode),
        tasks.length > 0 && h('span.pod-count', {}, `${done}/${tasks.length}`)),
      live && !RESTING.includes(mode) && h('div.pod-line', {}, h('span.pod-key', {}, 'Now'), h('span.pod-text', {}, live.title)),
      next && h('div.pod-line.event', {}, h('span.pod-key', {}, clockText(new Date(next.start))),
        h('span.pod-text', {}, next.title), h('span.pod-until', {},
          new Date(next.start) <= now ? 'now' : until(new Date(next.start))))));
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

// Tasks suggested from mail: the HUD only tells, the deck's Inbox adds or dismisses (the HUD takes no clicks).
// An air raid alert shows in every mode, first.
function alertPod() {
  const a = ui.snap.alerts;
  if (!a?.active) return null;
  const since = a.since ? a.since.slice(11, 16) : '';
  return hudPod('air-alert', h('div.pod-label', {}, `Air raid alert · ${a.region}`),
    since && h('div.pod-say', {}, `Since ${since}`),
    a.districts.filter((d) => d.level === 'Red').map((d) => h('div.pod-mission', {}, h('span.pod-mark'), h('span.pod-text', {}, d.name), h('span.pod-project', {}, d.threats.join(', ')))));
}

function suggestionsPod() {
  const list = ui.snap.inbox?.suggestions || [];
  if (!list.length) return null;
  return hudPod('suggested', h('div.pod-label', {}, `From mail · ${list.length} to check`),
    list.slice(0, 2).map((m) => h('div.pod-mission', {}, h('span.pod-mark'), h('span.pod-text', {}, m.task_title))),
    h('div.pod-hint', {}, 'Add or dismiss in Sidekick → Inbox, or tell the assistant'));
}

function missionsPod(max = 5) {
  const open = ui.snap.today_tasks.filter((t) => !t.done).sort((a, b) => Number(b.started) - Number(a.started));
  if (!open.length) return null;
  return hudPod('missions', h('div.pod-label', {}, 'Missions'),
    open.slice(0, max).map((t) => h(`div.pod-mission${t.started ? '.live' : ''}`, {}, h('span.pod-mark'),
      h('span.pod-text', {}, t.title), h('span.pod-project', {}, projectLabel(t.project_id)))),
    open.length > max && h('div.pod-hint', {}, `+ ${open.length - max} more`));
}

// The page of the `tasks` window.
function hudOverlay() {
  const mode = ui.snap.mode?.mode || 'work';
  const corner = ui.snap.settings.hud_corner || 'top-right';
  document.body.dataset.corner = corner;
  document.body.dataset.mode = mode;
  const pods = [alertPod(), statusPod(), protocolPod(), assistantPod()];
  if (mode !== 'off') pods.push(...reminderPods());
  if (['work', 'mix', 'chill'].includes(mode)) pods.push(suggestionsPod());
  if (mode === 'work') pods.push(missionsPod());
  // Mix: work and evening together, so only the top three.
  if (mode === 'mix') pods.push(missionsPod(3));
  const shown = pods.filter(Boolean);
  // Stacked from the docked edge outwards: from the bottom, the first pod is the lowest.
  return corner.startsWith('bottom') ? shown.reverse() : shown;
}
