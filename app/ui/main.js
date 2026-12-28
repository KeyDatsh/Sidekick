'use strict';
// The page only draws state and calls commands; all rules live in the Rust core.
// User text always goes through textContent/value, never innerHTML.

const { invoke } = window.__TAURI__.core;
const { listen, emit } = window.__TAURI__.event;
// Which window this page is in: 'tasks' (the Ambient HUD, hud.js), 'control' (the Command Deck, deck.js),
// 'meeting' (subtitles, see-through). See window.rs.
const ROLE = window.__TAURI__.window.getCurrentWindow().label;
const CONTROL = ROLE === 'control';

const ui = { active: false, view: 'deck', day: null, reportDay: null, editing: null, draft: null, snap: null };
// Subtitles arrive as events between refreshes; the snapshot brings back the saved ones after a reload.
const meeting = { status: { running: false, note: '', error: false }, lines: [], partial: null };
// Pause mode: `held` while the key is down, `partial` meanwhile, `last` the finished phrase.
const pause = { held: false, meeting: false, partial: null, last: null };
// The finished pause phrase stays on screen this long, so it can be read out to the call.
const PAUSE_SHOWN_MS = 30_000;
const root = document.getElementById('app');
// A task being dragged to a new place in its list, see the reordering handlers.
let reorder = null;

// Small DOM helper: h('button.primary', { onclick }, 'text', child…)
function h(spec, props, ...children) {
  const [tag, ...classes] = spec.split('.');
  const el = document.createElement(tag || 'div');
  el.className = classes.join(' ');
  for (const [k, v] of Object.entries(props || {})) {
    if (k in el) el[k] = v;
    else el.setAttribute(k, v);
  }
  el.append(...children.flat().filter((c) => c !== null && c !== undefined && c !== false));
  return el;
}

// Line icons, drawn in the text colour. The path data is ours and fixed.
const ICONS = {
  gear: [['circle', { cx: 12, cy: 12, r: 3 }], ['path', { d: 'M19.4 15a1.7 1.7 0 0 0 .3 1.8l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1.7 1.7 0 0 0-2.8 1.2V21a2 2 0 1 1-4 0v-.1a1.7 1.7 0 0 0-2.8-1.2l-.1.1a2 2 0 1 1-2.8-2.8l.1-.1a1.7 1.7 0 0 0-1.2-2.8H3a2 2 0 1 1 0-4h.1a1.7 1.7 0 0 0 1.2-2.8l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1.7 1.7 0 0 0 2.8-1.2V3a2 2 0 1 1 4 0v.1a1.7 1.7 0 0 0 2.8 1.2l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1.7 1.7 0 0 0 1.2 2.8H21a2 2 0 1 1 0 4h-.1a1.7 1.7 0 0 0-1.5 1z' }]],
  mic: [['rect', { x: 9, y: 2, width: 6, height: 12, rx: 3 }], ['path', { d: 'M5 10v2a7 7 0 0 0 14 0v-2M12 19v3' }]],
  spark: [['path', { d: 'M12 3l1.9 5.1L19 10l-5.1 1.9L12 17l-1.9-5.1L5 10l5.1-1.9z' }], ['path', { d: 'M19 15l.7 1.8 1.8.7-1.8.7L19 20l-.7-1.8-1.8-.7 1.8-.7z' }]],
  move: [['rect', { x: 3, y: 5, width: 18, height: 16, rx: 2 }], ['path', { d: 'M16 3v4M8 3v4M3 11h18' }], ['path', { d: 'M10 16h6M14 14l2 2-2 2' }]],
};
function icon(name, size = 14) {
  const ns = 'http://www.w3.org/2000/svg';
  const make = (tag, attrs) => {
    const el = document.createElementNS(ns, tag);
    for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
    return el;
  };
  const svg = make('svg', { width: size, height: size, viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor',
    'stroke-width': 2, 'stroke-linecap': 'round', 'stroke-linejoin': 'round', 'aria-hidden': 'true' });
  svg.append(...ICONS[name].map(([tag, attrs]) => make(tag, attrs)));
  return svg;
}

let toastTimer;
function toast(text, info) {
  const el = document.getElementById('toast');
  el.textContent = text;
  el.className = info ? 'on info' : 'on';
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => (el.className = ''), 5000);
}

async function call(cmd, args) {
  try {
    return await invoke(cmd, args);
  } catch (e) {
    toast(String(e));
    throw e;
  }
}

// Runs an action and redraws; errors are already on screen.
const act = (fn) => async (...args) => {
  try {
    await fn(...args);
    await refresh();
  } catch (e) {
    console.error(e);
  }
};

// Dates

const WEEKDAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
const date = (iso) => new Date(iso + 'T00:00:00');
const isoOf = (d) =>
  `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`;
const addDays = (iso, n) => {
  const d = date(iso);
  d.setDate(d.getDate() + n);
  return isoOf(d);
};
// The working day after `iso`: weekends are skipped, as in the day strip.
const nextWorkday = (iso) => {
  let d = addDays(iso, 1);
  while ([0, 6].includes(date(d).getDay())) d = addDays(d, 1);
  return d;
};
const dayShort = (iso) => (iso === null ? 'Later' : `${WEEKDAYS[date(iso).getDay()]} ${date(iso).getDate()}`);
const dayName = (iso) => {
  if (iso === ui.snap.today) return 'Today';
  if (iso === addDays(ui.snap.today, 1)) return 'Tomorrow';
  return dayShort(iso);
};
const dayLong = (iso) => date(iso).toLocaleDateString('en-GB', { weekday: 'long', day: 'numeric', month: 'long' });

const projectLabel = (id) => {
  const p = ui.snap.projects.find((p) => p.id === id);
  return p ? (p.name ? `${p.client} · ${p.name}` : p.client) : '';
};
const carried = (t) => {
  if (!t.carried_from) return '';
  return t.carried_from === addDays(ui.snap.today, -1) ? 'from yesterday' : `from ${dayShort(t.carried_from)}`;
};
const hotkeyLabel = (s) => s.replace(/Key|Digit/g, '').replaceAll('+', ' + ');
// plural(3, 'request', 'requests') → '3 requests'
const plural = (n, one, many) => `${n} ${n === 1 ? one : many}`;
const duration = (m) => (m < 60 ? `${m} min` : `${Math.round(m / 6) / 10} h`);

// Data and drawing

let refreshing = 0;
// `echo`: false when the refresh answers a 'changed' event, so the deck does not send one back (a loop).
async function refresh(echo = true) {
  const mine = ++refreshing;
  const snap = await call('snapshot', { day: ui.day === 'later' ? null : ui.day ?? (ui.snap && ui.snap.today) });
  if (mine !== refreshing) return; // a newer refresh is on its way
  const firstLoad = !ui.snap;
  const newDay = ui.snap && ui.snap.today !== snap.today;
  ui.snap = snap;
  meeting.status = snap.meeting.status;
  if (snap.meeting.lines.length >= meeting.lines.length || !meeting.status.running) {
    meeting.lines = snap.meeting.lines.map((l) => (l.speaker === 'me'
      ? { me: true, uk: l.original, en: l.translation }
      : { uk: l.translation, en: l.original }));
  }
  if (firstLoad || newDay) {
    ui.day = snap.today;
    if (firstLoad && snap.active && CONTROL) {
      ui.active = true;
      // Active at the first load means a fresh launch: the start screen, unless a hotkey needs fixing.
      ui.view = snap.hotkeys_ok ? 'start' : 'settings';
      // The deck was shown before this page listened for it: start what showing it starts.
      deckPolling(true);
      setTimeout(deckBoot);
    }
    return refresh(echo);
  }
  ui.layout = snap.layout;
  draw();
  if (CONTROL && echo) emit('changed').catch(console.error);
}

function draw() {
  if (reorder?.started) return; // the drop refreshes
  document.body.className = `${ROLE}${ui.layout ? ' layout' : ''}${ui.deckFocused ? ' covered' : ''}`;
  document.documentElement.style.setProperty('--opacity', ui.snap.settings.opacity / 100);
  if (CONTROL) {
    drawDeck(HOME_VIEWS.includes(ui.view) ? null : views[ui.view]());
    deck.shell.input.toggleAttribute('data-focus', HOME_VIEWS.includes(ui.view) && !ui.snap.assistant.confirm);
  } else {
    const view = ROLE === 'tasks' ? hudOverlay : meetingOverlay;
    const nodes = [...view().filter(Boolean), ...[moveMenu()].filter(Boolean)];
    // The HUD is replaced only when it changes: replacing it restarts its animations, which shows as a blink.
    const sign = ROLE === 'tasks' ? nodes.map((n) => n.outerHTML.replace(/--phase:[^;"]*;?/g, '')).join('') : null;
    if (sign === null || sign !== ui.hudSign) {
      ui.hudSign = sign;
      root.replaceChildren(...nodes);
    }
  }
  const opened = root.querySelector('.menu button');
  if (opened && !root.querySelector('.menu').contains(document.activeElement)) opened.focus();
  for (const el of root.querySelectorAll('.subs')) el.scrollTop = el.scrollHeight;
  const focus = root.querySelector('[data-focus]');
  if (CONTROL && ui.active && focus && !ui.moveMenu) focus.focus();
  if (ROLE === 'meeting') wantMeetingWindow(meeting.status.running || !!pauseCard());
}

// The meeting window shows only while it has something on it.
let meetingShown = null;
function wantMeetingWindow(show) {
  if (show === meetingShown) return;
  meetingShown = show;
  invoke('meeting_window', { show }).catch(console.error);
}

function go(view) {
  ui.view = view;
  ui.auth = undefined; // checked again on the next visit to the settings
  ui.openApps = null;
  ui.editing = null;
  ui.moveMenu = null;
  refresh().catch(console.error);
}

// The see-through windows move by dragging anywhere, in layout mode.
root.addEventListener('mousedown', (e) => {
  // The deck fills its monitor: nothing to drag.
  if (CONTROL || e.button !== 0 || e.detail > 1 || !ui.layout) return;
  e.preventDefault();
  window.__TAURI__.window.getCurrentWindow().startDragging().catch(console.error);
});

// Open tasks are reordered by dragging them up or down. A move of a few pixels starts it, so a plain
// click on the title still opens the task. Redraws wait until the drop: they would replace the rows.
root.addEventListener('mousedown', (e) => {
  const row = e.target.closest('.task.open');
  if (!CONTROL || e.button !== 0 || !row || e.target.closest('select, input, textarea, .acts')) return;
  reorder = { row, startY: e.clientY, grab: e.clientY - row.getBoundingClientRect().top, started: false };
});
document.addEventListener('mousemove', (e) => {
  if (!reorder) return;
  const { row } = reorder;
  if (!reorder.started) {
    if (Math.abs(e.clientY - reorder.startY) < 5) return;
    reorder.started = true;
    row.classList.add('dragging');
    document.body.classList.add('reordering');
  }
  const others = [...row.parentElement.querySelectorAll('.task.open')].filter((r) => r !== row);
  const before = others.find((r) => { const b = r.getBoundingClientRect(); return e.clientY < b.top + b.height / 2; });
  if (before && row.nextElementSibling !== before) before.before(row);
  else if (!before && others.length && others.at(-1).nextElementSibling !== row) others.at(-1).after(row);
  // The row follows the mouse from wherever the list now puts it.
  row.style.transform = '';
  row.style.transform = `translateY(${e.clientY - reorder.grab - row.getBoundingClientRect().top}px)`;
});
document.addEventListener('mouseup', () => {
  if (!reorder) return;
  const { row, started } = reorder;
  reorder = null;
  if (!started) return;
  // The mouseup ends over the title button: that click must not open the task.
  document.addEventListener('click', (e) => { e.stopPropagation(); e.preventDefault(); }, { capture: true, once: true });
  row.classList.remove('dragging');
  row.style.transform = '';
  document.body.classList.remove('reordering');
  const ids = [...row.parentElement.querySelectorAll('.task.open')].map((r) => Number(r.dataset.id));
  act(() => call('reorder_tasks', { ids }))();
});

// Kept for the places that mark a drag area; any empty spot drags now.
function drag(el) {
  return el;
}

// The deck's top bar has the navigation (deck.js): views no longer draw their own.
function header() {
  return null;
}

// Subtitle lines, newest at the bottom; the unfinished phrase in grey.
function subtitles(limit) {
  // Your own lines (pause mode): the English is what matters, the Ukrainian is the reminder.
  // The newest one of them is already in the pause card while that is shown.
  const all = pauseCard() && meeting.lines.at(-1)?.me ? meeting.lines.slice(0, -1) : meeting.lines;
  const lines = all.slice(-limit).map((l) => (l.me
    ? h('div.sub.me', {}, h('div.uk', {}, l.en), h('div.en', {}, `You: ${l.uk}`))
    : h('div.sub', {}, h('div.uk', {}, l.uk), h('div.en', {}, l.en))));
  const p = meeting.partial;
  return h('div.subs', {}, lines, p && h('div.sub.partial', {}, h('div.uk', {}, p.uk), h('div.en', {}, p.en)),
    !lines.length && !p && h('span.muted', {}, 'Waiting for someone to speak…'));
}

function pauseCard() {
  if (pause.held) {
    const p = pause.partial;
    return h('div.card.pausing', {},
      h('b', {}, 'Paused: only the assistant hears you'),
      !pause.meeting && h('span.muted', {}, 'The meeting is not running, so there is no translation. The call still cannot hear you.'),
      p && h('div.say', {}, p.en), p && h('span.muted', {}, p.uk));
  }
  const last = pause.last;
  if (!last || Date.now() - last.at > PAUSE_SHOWN_MS) return null;
  return h('div.card.said', {},
    last.en ? h('div.say', {}, last.en) : h('span.muted', {}, 'Didn’t catch that, try again.'),
    last.uk && h('span.muted', {}, last.uk));
}

function meetingNote() {
  const s = meeting.status;
  return s.note && h(`span.grow.clip${s.error ? '.bad' : '.muted'}`, { title: s.note }, s.note);
}

// In layout mode the see-through windows say how to move them.
const layoutHint = () => ui.layout && h('div.hint', {}, 'Drag to move. Drag the edges to resize.');

function meetingOverlay() {
  if (!meeting.status.running && !pauseCard()) {
    return [h('b', {}, 'Meeting window'), h('span.muted.grow', {}, 'Subtitles and the pause-mode phrase show up here.'), layoutHint()];
  }
  return [
    meeting.status.running ? subtitles(pauseCard() ? 3 : 20) : h('span.grow'),
    pauseCard(),
    h('div.row', {}, meetingNote() || h('span.grow'), h('span.dim', {}, `${hotkeyLabel(ui.snap.settings.toggle_hotkey)}: controls`)),
    layoutHint(),
  ];
}

// Deleting from the list takes a second click on the same button; `ui.deleting` keeps the asked
// task across redraws and forgets it after a while.
let deletingTimer;
function askDelete(id) {
  ui.deleting = id;
  clearTimeout(deletingTimer);
  deletingTimer = setTimeout(() => { ui.deleting = null; draw(); }, 4000);
  draw();
}

function taskRow(t) {
  const sure = ui.deleting === t.id;
  const remove = h(`button${sure ? '.bad' : ''}`, {
    title: 'Delete task',
    onclick: sure
      ? act(async () => { ui.deleting = null; await call('delete_task', { id: t.id }); })
      : () => askDelete(t.id),
  }, sure ? 'Really delete?' : '✕');
  const start = act(() => call('set_started', { id: t.id, started: !t.started }));
  const moving = ui.moveMenu?.id === t.id;
  const move = h(`button.move${moving ? '.on' : ''}`, {
    title: 'Move to another day',
    ariaLabel: 'Move to another day',
    ariaHasPopup: 'menu',
    ariaExpanded: String(moving),
    onclick: (e) => openMoveMenu(t, e.currentTarget),
  }, icon('move'));
  return h(`div.task${t.done ? '.done' : '.open'}${sure ? '.asking' : ''}${moving ? '.moving' : ''}`, { 'data-id': t.id },
    h(`button.check${t.done ? '.done' : t.started ? '.started' : ''}`, {
      title: t.done ? 'Reopen' : 'Done',
      onclick: act(() => call('set_done', { id: t.id, done: !t.done })),
    }, t.done ? '✓' : ''),
    h('button.title.clip', { title: t.body || t.title, onclick: () => { ui.editing = t; ui.view = 'edit'; draw(); } }, t.title),
    t.started && !t.done && h('span.dim', {}, 'in progress'),
    h('span.dim', {}, carried(t)),
    h('span.acts', {},
      !t.done && h('button', { onclick: start, title: 'Mark as started (it goes into the report)' }, t.started ? '■' : '▶'),
      !t.done && move, remove),
    projectLabel(t.project_id) && h('span.chip', {}, projectLabel(t.project_id)));
}

// The menu of days a task moves to. It is drawn over everything, by the button that opened it;
// `ui.moveMenu` keeps it open across redraws.
function openMoveMenu(t, button) {
  if (ui.moveMenu?.id === t.id) {
    ui.moveMenu = null;
    return draw();
  }
  const r = button.getBoundingClientRect();
  ui.moveMenu = { id: t.id, task: t, right: window.innerWidth - r.right, top: r.bottom + 4, bottom: window.innerHeight - r.top + 4 };
  draw();
}

function closeMoveMenu() {
  if (!ui.moveMenu) return false;
  ui.moveMenu = null;
  draw();
  return true;
}

function moveMenu() {
  const m = ui.moveMenu;
  if (!m || !ui.active) return null;
  const t = m.task;
  // «next day»: the working day after the task's own day, so the task moves one day on.
  const next = t.day && nextWorkday(t.day);
  const days = ui.snap.tabs.map((tab) => tab.day).filter((d) => d !== t.day && d !== next);
  const item = (text, day) => h('button', {
    role: 'menuitem',
    onclick: () => { ui.moveMenu = null; act(() => call('move_task', { id: t.id, day }))(); },
  }, text);
  const items = [next && item(`next day · ${dayShort(next)}`, next), ...days.map((d) => item(d ? dayName(d) : 'Later', d))]
    .filter(Boolean);
  const menu = h('div.menu', { role: 'menu', ariaLabel: 'Move to' }, h('span.dim', {}, 'Move to'), items);
  menu.style.right = `${m.right}px`;
  // Downwards, unless the window ends too soon.
  if (window.innerHeight - m.top < 34 + items.length * 30) menu.style.bottom = `${m.bottom}px`;
  else menu.style.top = `${m.top}px`;
  return menu;
}

document.addEventListener('mousedown', (e) => {
  if (ui.moveMenu && !e.target.closest('.menu, button.move')) closeMoveMenu();
}, true);

// Client and project picker shared by the quick task and the editor. `form.project` is the result.
// A client may have several projects; a project with an empty name stands for the client as a whole.
// The projects come most recently used first, so the first one of a client is its latest.
function projectPicker(form) {
  const box = h('div.col');
  let filter = '';
  // null, 'client' (new client and its first project) or 'project' (new project of the chosen client).
  let adding = null;
  const current = () => ui.snap.projects.find((p) => p.id === form.project);
  let client = current()?.client ?? null;
  const clients = () => [...new Set(ui.snap.projects.map((p) => p.client))];
  const projectsOf = (c) => ui.snap.projects.filter((p) => p.client === c);
  const chip = (on, text, onclick) => h(`button.choice${on ? '.on' : ''}`, { type: 'button', onclick }, text);
  const plus = (what, text) => h(`button.choice.ghost${adding === what ? '.on' : ''}`, { type: 'button',
    onclick: () => { adding = adding === what ? null : what; paint(); } }, text);

  const clientList = h('div.row.wrap');
  const projectList = h('div.row.wrap');
  const projectRow = h('div.col', {}, h('label', {}, 'Project'), projectList);
  const newClient = h('input', { placeholder: 'Client' });
  const newName = h('input', { placeholder: 'Project (optional)' });
  const newRow = h('div.row', {}, newClient, newName, h('button', { type: 'button', onclick: () => add() }, 'Add'));
  newRow.addEventListener('keydown', (e) => { if (e.key === 'Enter') { e.preventDefault(); e.stopPropagation(); add(); } });

  const paint = () => {
    const f = filter.toLowerCase();
    const shown = clients().filter((c) => !f || c.toLowerCase().includes(f)
      || projectsOf(c).some((p) => p.name.toLowerCase().includes(f)));
    clientList.replaceChildren(
      // Suggested by the AI and created with the task; a click drops it.
      !!form.newProject && h('button.choice.on', { type: 'button', title: 'Will be created together with the task. Click to remove.',
        onclick: () => { form.newProject = null; paint(); } },
      `+ ${form.newProject.client}${form.newProject.name ? ` · ${form.newProject.name}` : ''} (new)`),
      ...shown.slice(0, 10).map((c) => chip(client === c && !form.newProject, c, () => {
        client = c;
        form.project = projectsOf(c)[0].id;
        form.newProject = null;
        adding = null;
        paint();
      })),
      chip(form.project === null && !form.newProject, 'No client', () => {
        client = null; form.project = null; form.newProject = null; adding = null; paint();
      }),
      plus('client', '+ New client'));
    projectRow.style.display = client && !form.newProject ? '' : 'none';
    if (client) {
      projectList.replaceChildren(
        ...projectsOf(client).map((p) => chip(form.project === p.id, p.name || 'No project',
          () => { form.project = p.id; form.newProject = null; paint(); })),
        plus('project', '+ New project'));
    }
    newRow.style.display = adding ? 'flex' : 'none';
    newClient.style.display = adding === 'client' ? '' : 'none';
    newName.placeholder = adding === 'client' ? 'Project (optional)' : `New project for “${client}”`;
  };

  const add = async () => {
    const c = adding === 'client' ? newClient.value : client;
    try {
      form.project = await call('add_project', { client: c, name: newName.value });
      form.newProject = null;
      ui.snap.projects = (await call('snapshot', { day: ui.snap.today })).projects;
      client = current()?.client ?? null;
      adding = null;
      newClient.value = newName.value = '';
      paint();
    } catch (e) {
      console.error(e);
    }
  };

  box.append(
    h('div.row', {}, h('label.grow', {}, 'Client'),
      clients().length > 6 && h('input', { placeholder: 'Search', style: 'width:140px', oninput: (e) => { filter = e.target.value; paint(); } })),
    clientList, projectRow, newRow);
  paint();
  return box;
}

function taskForm(title, form, submitText, onsubmit, extra, titleExtra) {
  const save = async (e) => {
    e.preventDefault();
    try {
      await onsubmit(form);
    } catch (err) {
      console.error(err);
    }
  };
  return [
    drag(h('div.row', {}, h('h1.grow', {}, title), titleExtra)),
    h('form.col.grow', { style: 'gap:10px;min-height:0', onsubmit: save, onkeydown: (e) => { if (e.key === 'Enter' && e.ctrlKey) save(e); } },
      h('label.col', {}, 'Title', h('input', { value: form.title, 'data-focus': '', oninput: (e) => (form.title = e.target.value) })),
      h('label.col', {}, 'Description', h('textarea', { value: form.body, rows: 3, oninput: (e) => (form.body = e.target.value) })),
      projectPicker(form),
      h('span.grow'),
      h('div.row', {}, extra, h('span.grow'),
        h('button.ghost', { type: 'button', onclick: escape }, 'Esc'),
        h('button.primary', { type: 'submit' }, submitText))),
  ];
}

// Claude sign-in through `ant auth login`. The state lives in `ui`: every refresh draws the view anew.
// ui.auth: undefined (not checked), null (checking), or what `claude_auth_source` returned.
// ui.login: null, { busy }, or { url, busy } while the page in the browser waits for the code.
function loadAuth() {
  ui.auth = null;
  invoke('claude_auth_source').then((source) => (ui.auth = source), () => (ui.auth = 'none')).finally(() => ui.snap && draw());
}

async function startLogin() {
  ui.login = { busy: true };
  draw();
  try {
    ui.login = { url: await call('start_claude_login') };
  } catch {
    ui.login = null;
  }
  draw();
}

async function finishLogin(code) {
  ui.login.busy = true;
  draw();
  try {
    toast(await call('finish_claude_login', { code }), true);
    loadAuth();
  } catch {
    // The login is used up either way: the button starts a new one.
  }
  ui.login = null;
  draw();
}

function cancelLogin() {
  ui.login = null;
  invoke('cancel_claude_login').catch(console.error);
  draw();
}

function claudeLogin() {
  const login = ui.login;
  if (login?.url) {
    const code = h('input', { placeholder: 'Code from the sign-in page', autocomplete: 'off', 'data-focus': '',
      onkeydown: (e) => e.key === 'Enter' && finishLogin(code.value) });
    return h('div.col', {},
      h('span.dim', {}, 'The sign-in page opened in your browser. Sign in and it shows a code: paste it here.'),
      h('div.row', {}, code,
        h('button', { onclick: () => finishLogin(code.value), disabled: !!login.busy }, login.busy ? 'Checking…' : 'Done'),
        h('button.ghost', { onclick: cancelLogin }, 'Cancel')),
      h('button.ghost', { style: 'align-self:flex-start', onclick: () => navigator.clipboard.writeText(login.url)
        .then(() => toast('Link copied', true), () => toast('Could not copy')) },
      'Browser did not open? Copy the link'));
  }
  const text = {
    key: 'Using the saved API key below.',
    ant: 'Signed in to Claude.',
    expired: 'The Claude sign-in has expired or was never done: the report will use task titles.',
    none: 'Signing in needs ant (Anthropic CLI) in Windows or WSL: the report will use task titles.',
  }[ui.auth] ?? 'Checking…';
  const button = ['ant', 'expired'].includes(ui.auth) && h('button', { onclick: startLogin, disabled: !!login?.busy },
    login?.busy ? 'Opening…' : ui.auth === 'ant' ? 'Sign in again' : 'Sign in');
  return h('div.col', {}, h('div.row', {}, h(ui.auth === 'expired' ? 'span.bad.grow' : 'span.muted.grow', {}, text), button));
}

// «Start work» opens the work apps, «Finish work» closes them. `ui.work`: what is under way.
async function work(command, busyText) {
  ui.work = busyText;
  draw();
  try {
    toast(await call(command), true);
  } catch {
    // call() showed the error
  }
  ui.work = null;
  draw();
}


// Settings: start with Windows, and the work apps. `ui.openApps`: apps with a window open, to pick from.
// The saved folder links, loaded on each visit to the settings.
function folderLinks() {
  const box = h('div.col', { style: 'gap:2px' }, h('span.muted', {}, 'Loading…'));
  const load = () => call('folder_links').then((links) => box.replaceChildren(
    ...links.length ? [] : [h('span.muted', {}, 'None yet: folders are linked in the report.')],
    ...links.map((l) => h('div.row', {},
      h('span.grow.clip', { title: l.path }, folderName(l.path)),
      folderSelect(l.path, l.project, load),
      h('button.ghost', { title: 'Forget this folder', ariaLabel: `Forget ${folderName(l.path)}`,
        onclick: () => call('forget_folder', { path: l.path }).then(load, console.error) }, '✕'))),
  ), console.error);
  load();
  return box;
}

// Settings: Jira Cloud, Gmail and Outlook (inbox.rs).
function inboxSettings(s, save) {
  const inbox = ui.snap.inbox;
  const st = inbox.status;
  const field = (key, label, placeholder) => h('label.col.grow', {}, label,
    h('input', { value: s[key], placeholder, autocomplete: 'off', spellcheck: false,
      onchange: (e) => { s[key] = e.target.value.trim(); save(); } }));
  const secret = (name, label) => {
    const input = h('input', { type: 'password', autocomplete: 'off',
      placeholder: inbox.secrets[name] ? 'Saved · type to replace' : label });
    return h('div.row', {}, input, h('button', { onclick: act(async () => {
      await call('set_inbox_secret', { name, value: input.value });
      toast(input.value.trim() ? 'Saved' : 'Removed', true);
      input.value = '';
    }) }, 'Save'));
  };
  const line = (text) => text && h(/rejected|cannot|error|expired|failed|no jira/i.test(text) ? 'span.bad' : 'span.dim', {}, text);
  const code = st.outlook_code;
  return h('div.col', {},
    h('h3', {}, 'Jira Cloud'),
    h('div.row', {}, field('jira_site', 'Site', 'yourcompany.atlassian.net'), field('jira_email', 'Your Atlassian email', 'you@company.com')),
    h('label', {}, 'API token (id.atlassian.com → Security → API tokens)'), secret('jira_token', 'API token'),
    line(st.jira),
    h('h3', {}, 'Gmail'),
    field('gmail_address', 'Address', 'you@gmail.com'),
    h('label', {}, 'App password (myaccount.google.com → Security → App passwords; needs 2-step verification)'),
    secret('gmail_password', 'App password'),
    line(st.gmail),
    h('h3', {}, 'Outlook'),
    h('span.dim', {}, 'Microsoft lets mail apps in only through an app you register (free, once): portal.azure.com → App registrations → ' +
      'New registration, “Personal Microsoft accounts” (or any accounts for work mail) → Register; then Authentication → ' +
      'Allow public client flows: Yes → Save. Paste its Application (client) ID below; mail access is asked at sign-in.'),
    h('div.row', {}, field('outlook_address', 'Address', 'you@outlook.com'), field('outlook_client_id', 'Application (client) ID', '00000000-0000-…')),
    h('div.row', {},
      h('button', { onclick: act(async () => {
        const c = await call('outlook_sign_in');
        call('open_link', { url: c.verification_uri }).catch(() => {});
        draw();
      }) }, inbox.secrets.outlook_refresh ? 'Sign in again' : 'Sign in with Microsoft'),
      code && h('span', {}, 'Type ', h('b', {}, code.user_code), ` at ${code.verification_uri}`),
      !code && inbox.secrets.outlook_refresh && h('span.dim', {}, 'Signed in')),
    line(st.outlook),
    h('label.row', {}, h('input', { type: 'checkbox', checked: s.mail_tasks,
      onchange: (e) => { s.mail_tasks = e.target.checked; save(); } }), 'Suggest tasks from new mail (Claude reads it)'),
    h('div.row', {},
      h('button.ghost', { disabled: st.checking, onclick: act(() => call('check_inbox')) }, st.checking ? 'Checking…' : 'Check now'),
      st.checked && h('span.dim', {}, `Last checked ${st.checked}. Every 5 minutes.`)));
}

function workAppsSettings(s, save) {
  return h('div.col', {},
    h('label.row', {}, h('input', { type: 'checkbox', checked: s.autostart,
      onchange: (e) => { s.autostart = e.target.checked; save(); } }), 'Start Sidekick with Windows'),
    appList(s, 'work_apps', save),
    h('span.dim', {}, 'Closing first asks the apps to close themselves, then after 5 seconds closes any that are left (for example, hidden in the tray).'));
}

// An editable list of apps in the settings (`key`: work_apps, evening_apps, always_apps).
function appList(s, key, save) {
  const has = (app) => s[key].some((a) => a.path.toLowerCase() === app.path.toLowerCase());
  const add = (app) => { if (!has(app)) { s[key] = [...s[key], app]; save(); } };
  const picking = ui.openAppsFor === key;
  const pick = () => {
    ui.openAppsFor = key;
    ui.openApps = [];
    draw();
    call('open_apps').then((list) => { ui.openApps = list; draw(); }, () => { ui.openApps = null; draw(); });
  };
  const path = h('input', { placeholder: 'Or a path to an .exe', autocomplete: 'off' });
  const addPath = () => {
    const p = path.value.trim().replace(/^"|"$/g, '');
    if (!/\.exe$/i.test(p)) return toast('A path to an .exe is needed');
    const name = p.split(/[\\/]/).pop().replace(/\.exe$/i, '');
    add({ name: name.charAt(0).toUpperCase() + name.slice(1), path: p, app_id: null });
  };
  const offered = (ui.openApps || []).filter((a) => !has(a));
  return h('div.col', {},
    h('div.row.wrap', {},
      s[key].map((a) => h('span.chip', { title: a.app_id || a.path }, a.name, ' ',
        h('button.ghost', { style: 'padding:0 4px', title: 'Remove', onclick: () => {
          s[key] = s[key].filter((x) => x !== a);
          save();
        } }, '✕'))),
      !s[key].length && h('span.muted', {}, 'None yet.')),
    !picking || ui.openApps === null
      ? h('button.ghost', { style: 'align-self:flex-start', onclick: pick }, '+ Add from open apps')
      : h('div.row.wrap', {},
        !ui.openApps.length ? h('span.muted', {}, 'Looking…')
          : offered.length ? offered.map((a) => h('button.choice', { title: a.app_id || a.path, onclick: () => add(a) }, `+ ${a.name}`))
            : h('span.muted', {}, 'All open apps are already in the list.'),
        h('button.ghost', { onclick: () => { ui.openApps = null; ui.openAppsFor = null; draw(); } }, 'Done')),
    h('div.row', { onkeydown: (e) => { if (e.key === 'Enter') { e.preventDefault(); addPath(); } } },
      path, h('button', { onclick: addPath }, 'Add')));
}

const folderName = (path) => path.split(/[\\/]/).pop();

// Where a folder's work counts: a project, or nowhere. `current`: undefined when not linked yet.
function folderSelect(path, current, done) {
  return h('select', {
    title: path,
    style: 'width:auto;max-width:260px',
    onchange: async (e) => {
      const v = e.target.value;
      await call('assign_folder', { path, project: v === 'skip' ? null : Number(v) }).catch(console.error);
      done();
    },
  }, current === undefined && h('option', { disabled: true, selected: true }, 'Project…'),
  ui.snap.projects.map((p) => h('option', { value: p.id, selected: current === p.id }, projectLabel(p.id))),
  h('option', { value: 'skip', selected: current === null }, 'Ignore'));
}

// Until «Start the day», today's list opens with what the day holds: tasks, and how many came over.
function planBanner() {
  if (!ui.snap.plan_due || ui.day !== ui.snap.today) return null;
  const open = ui.snap.today_tasks.filter((t) => !t.done);
  const carried = open.filter((t) => t.carried_from);
  const yesterday = addDays(ui.snap.today, -1);
  const from = carried.every((t) => t.carried_from === yesterday) ? 'from yesterday' : 'from earlier days';
  const text = open.length
    ? `${plural(open.length, 'task', 'tasks')}${carried.length ? `, ${carried.length} carried over ${from}` : ''}. ` +
      'Move whatever does not fit to another day from the task menu.'
    : 'No tasks for today.';
  return h('div.plan', {},
    h('div.col.grow', { style: 'gap:2px' }, h('b', {}, 'Plan for today'), h('span.muted', {}, text)),
    h('button.primary', { onclick: act(() => call('plan_seen')) }, 'Start the day'));
}

// The AI drafts a task from notes: title, short description, project. `ui.aiBusy` while it works.
function openAi(notes) {
  ui.aiNotes = notes || '';
  ui.view = 'ai';
  draw();
}

async function aiDraft(notes) {
  ui.aiBusy = true;
  draw();
  try {
    return await call('ai_task', { notes });
  } finally {
    ui.aiBusy = false;
  }
}

const aiButton = (onclick, text = 'AI') => h('button.ai', {
  type: 'button', onclick, disabled: !!ui.aiBusy,
  title: 'AI writes a title and a short description and picks the project',
}, icon('spark'), ui.aiBusy ? 'Drafting…' : text);

// The report's steps, in order.
const STEPS = ['Projects', 'What was done', 'Finish'];

// The assistant lives in the backend (requests come from the window and the voice); `ui.snap.assistant`
// is what it shows, kept fresh by the `assistant` event.
function askAssistant(text) {
  if (!text.trim()) return;
  ui.askDraft = '';
  invoke('ask_assistant', { text }).catch(console.error);
}

// Recent assistant news shows on the HUD for a while.
const CARD_SHOWN_MS = 25_000;
ui.turnSeenAt = 0;

function assistantTurn(t) {
  if (t.me) return h('div.say.me', {}, t.text);
  return h(`div.say${t.error ? '.error' : ''}`, {},
    t.steps.length > 0 && h('div.steps-done', {}, t.steps.map((s) => h('div', {}, `· ${s}`))),
    h('div.en', { lang: 'en' }, t.text),
    t.uk && h('div.uk', { lang: 'uk' }, t.uk));
}

function confirmBox(question) {
  const [head, ...detail] = question.split('\n');
  return h('div.card.confirm', {},
    h('b', {}, head),
    detail.length > 0 && h('pre.detail', {}, detail.join('\n')),
    CONTROL
      ? h('div.row', {}, h('span.muted.grow', {}, 'Say “yes” or “no”, or click.'),
        h('button.ghost', { onclick: () => invoke('answer_assistant', { yes: false }) }, 'No'),
        h('button.primary', { onclick: () => invoke('answer_assistant', { yes: true }) }, 'Yes'))
      : h('span.muted', {}, 'Say “yes” or “no”.'));
}

function listeningLine(heard) {
  return h('div.row.listening', {}, h('span.dot.live'), h('span.grow', {}, heard || 'Listening…'));
}

const views = {
  tasks() {
    const tabs = ui.snap.tabs.map((t) => {
      const key = t.day ?? 'later';
      return h(`button${ui.day === key ? '.on' : ''}`, { onclick: () => { ui.day = key; refresh().catch(console.error); } },
        `${dayShort(t.day)} · ${t.open}`);
    });
    const input = h('input', {
      placeholder: 'New task…',
      'data-focus': '',
      title: 'Enter: add as is. Ctrl + Enter: draft the task with AI',
      onkeydown: async (e) => {
        if (e.key === 'Enter' && e.ctrlKey) return openAi(input.value);
        if (e.key !== 'Enter' || !input.value.trim()) return;
        await act(() => call('add_task', {
          title: input.value, body: '', project: null, day: ui.day === 'later' ? null : ui.day,
        }))();
      },
    });
    return [
      header(),
      h('div.days', {}, tabs),
      planBanner(),
      h('div.scroll', {}, ui.snap.tasks.map(taskRow), !ui.snap.tasks.length && h('span.muted', {}, 'Nothing here yet.')),
      h('div.row.add', {}, h('div.grow', {}, input), aiButton(() => openAi(input.value))),
      h('span.dim', {}, `${hotkeyLabel(ui.snap.settings.quick_hotkey)}: task from the clipboard.`),
    ];
  },

  // Notes in the user's own words; the AI turns them into a task in the form below.
  ai() {
    const notes = h('textarea', {
      value: ui.aiNotes || '',
      'data-focus': '',
      style: 'flex:1;min-height:120px',
      placeholder: 'Describe the task in your own words or paste a client’s email. AI writes a title and a short description and picks the client and project: an existing one or a new one.',
      oninput: (e) => (ui.aiNotes = e.target.value),
    });
    const run = async () => {
      if (!notes.value.trim() || ui.aiBusy) return;
      try {
        const d = await aiDraft(notes.value);
        ui.draft = { title: d.title, body: d.body, project: d.project ?? null, newProject: d.new_project,
          day: ui.day === 'later' ? null : ui.day, from: 'ai' };
        ui.aiNotes = '';
        ui.view = 'quick';
      } catch {
        // call() showed the error; the notes stay
      }
      draw();
    };
    notes.onkeydown = (e) => { if (e.key === 'Enter' && e.ctrlKey) { e.preventDefault(); run(); } };
    return [
      drag(h('div.row', {}, h('h1', {}, 'New task with AI'))),
      notes,
      h('div.row', {}, h('span.dim.grow', {}, 'Ctrl + Enter: draft. You can still edit the task afterwards.'),
        h('button.ghost', { onclick: escape }, 'Esc'),
        h('button.primary.ai', { onclick: run, disabled: !!ui.aiBusy }, icon('spark'), ui.aiBusy ? 'Drafting…' : 'Draft task')),
    ];
  },

  quick() {
    const form = ui.draft;
    const days = h('div.row.wrap');
    const paint = () => days.replaceChildren(h('label', {}, 'Day'), ...ui.snap.tabs.map((t) =>
      h(`button.choice${form.day === t.day ? '.on' : ''}`, { type: 'button', onclick: () => { form.day = t.day; paint(); } },
        t.day ? dayName(t.day) : 'Later')));
    paint();
    const fromAi = form.from === 'ai';
    // In the clipboard form: let the AI rewrite what was copied.
    const rewrite = !fromAi && aiButton(async () => {
      try {
        const d = await aiDraft([form.title, form.body].filter(Boolean).join('\n'));
        Object.assign(form, { title: d.title, body: d.body, project: d.project ?? null, newProject: d.new_project });
      } catch {
        // call() showed the error
      }
      draw();
    }, 'Draft with AI');
    return taskForm(fromAi ? 'New task: check it and create' : 'New task from the clipboard', form, 'Create · Enter', async (f) => {
      let project = f.project;
      if (f.newProject) project = await call('add_project', { client: f.newProject.client, name: f.newProject.name });
      await call('add_task', { title: f.title, body: f.body, project, day: f.day });
      ui.draft = null;
      if (fromAi) return go('tasks');
      ui.view = 'tasks';
      await invoke('deactivate');
    }, days, rewrite);
  },

  edit() {
    const t = ui.editing;
    const form = { title: t.title, body: t.body, project: t.project_id };
    const remove = h('button.ghost.bad', { type: 'button', onclick: () => {
      if (remove.dataset.sure) act(async () => { await call('delete_task', { id: t.id }); go('tasks'); })();
      remove.dataset.sure = '1';
      remove.textContent = 'Really delete?';
    } }, 'Delete');
    return taskForm('Task', form, 'Save', async (f) => {
      await call('update_task', { id: t.id, title: f.title, body: f.body, project: f.project });
      go('tasks');
    }, remove);
  },

  report() {
    const day = ui.reportDay ?? ui.snap.today;
    const body = h('div.scroll', {}, h('span.muted', {}, 'Loading…'));
    const generate = h('button', {}, 'Draft');
    const copyAll = h('button', {}, 'Copy all');
    const stepper = h('div.steps');
    const actions = h('div.row');
    ui.reportStep ??= 1;
    let rows = [];
    let unassigned = [];
    let memos = {};
    const load = (report) => { rows = report.rows; unassigned = report.unassigned; memos = report.task_memos; paint(); };
    // Tasks in progress or done that day, each with the project it belongs to.
    const tasks = () => rows.flatMap((r) => r.tasks.map((t) => ({ task: t, label: r.label })));
    const paint = () => {
      const list = tasks();
      // Every folder with Claude Code work or commits that day, with the project it counts for.
      const folders = [
        ...unassigned.map((f) => ({ folder: f, project: undefined })),
        ...rows.flatMap((r) => r.work.map((f) => ({ folder: f, project: r.project_id }))),
      ];
      generate.textContent = list.some(({ task }) => memos[task.id]) ? 'Redraft' : 'Draft';
      generate.disabled = copyAll.disabled = !list.length;
      const step = ui.reportStep;
      stepper.replaceChildren(...STEPS.map((name, i) => h(`button.step${step === i + 1 ? '.on' : ''}`, {
        onclick: () => { ui.reportStep = i + 1; paint(); },
      }, h('span.num', {}, String(i + 1)), name)));
      const next = (text) => h('button.primary', { onclick: () => { ui.reportStep = step + 1; paint(); } }, text);
      const left = unassigned.length;
      // Parts left out are false, which replaceChildren would show as the word.
      const parts = {
        1: [
          h('span.muted', {}, 'Folders Claude Code worked in that day: pick the project each belongs to. The choice is remembered.'),
          ...folders.map(folderCard),
          !folders.length && h('span.muted', {}, 'Nothing in Claude Code that day.'),
        ],
        2: [
          h('span.muted', {}, 'What was done on each task, briefly, for the client. You can edit the text.'),
          ...list.map(taskCard),
          !list.length && h('span.muted', {}, 'No tasks were started or closed that day.'),
        ],
        3: [finishCard(list)],
      };
      body.replaceChildren(...parts[step].filter(Boolean));
      actions.replaceChildren(...{
        1: [h(`span.grow.${left ? 'bad' : 'dim'}`, {}, left ? `No project: ${plural(left, 'folder', 'folders')}` : ''),
          next('Next: what was done')],
        2: [h('span.grow'), generate, copyAll, next('Next')],
        3: [],
      }[step]);
    };
    // The last step: the day in numbers, then the work apps close and the window steps aside.
    const finishCard = (list) => {
      const done = list.filter(({ task }) => task.done).length;
      const apps = ui.snap.settings.work_apps;
      const finish = h('button.primary', { disabled: !!ui.work }, ui.work || '■ Finish work');
      finish.onclick = async () => {
        if (apps.length) await work('finish_work', 'Closing…');
        ui.reportStep = 1;
        go('tasks');
        invoke('deactivate').catch(console.error);
      };
      return h('div.col', { style: 'gap:10px' },
        h('span', {}, `Done: ${done}, in progress: ${list.length - done}.`),
        h('span.muted', {}, apps.length
          ? `Work apps to close: ${apps.map((a) => a.name).join(', ')}.`
          : 'No work apps set up: the window just hides.'),
        h('div.row', {}, finish));
    };
    // Work done in the project's folders: Claude Code requests, active time, commits.
    const workLine = (work) => {
      const requests = work.reduce((a, f) => a + f.requests.length, 0);
      const commits = work.reduce((a, f) => a + f.commits.length, 0);
      const active = work.reduce((a, f) => a + f.active_minutes, 0);
      const parts = [];
      if (requests) parts.push(`Claude Code: ${plural(requests, 'request', 'requests')}${active ? `, ~${duration(active)}` : ''}`);
      if (commits) parts.push(plural(commits, 'commit', 'commits'));
      return parts.join(' · ');
    };
    // A task in progress or done that day, with its summary for the client.
    const taskCard = ({ task, label }) => {
      const count = h('span.dim');
      const memo = h('textarea', { value: memos[task.id] ?? '', rows: 2, lang: 'en', placeholder: 'What was done, for the client' });
      const counter = () => {
        const n = [...memo.value].length;
        count.textContent = `${n} / 140`;
        count.className = n > 140 ? 'dim bad' : 'dim';
      };
      memo.oninput = () => { memos[task.id] = memo.value; counter(); };
      memo.onchange = () => call('save_task_memo', { day, task: task.id, memo: memo.value }).catch(console.error);
      counter();
      return h('div.card', {},
        h('div.row', {}, h('b.grow.clip', { title: task.title }, task.title),
          h('span.dim', {}, `${task.done ? 'done' : 'in progress'} · ${label}`),
          h('button', { onclick: () => copy(memo.value) }, 'Copy')),
        memo,
        h('div.row', {}, h('span.dim.grow.clip', { title: task.body }, task.body), count));
    };
    const folderCard = ({ folder: f, project }) => {
      const pick = folderSelect(f.path, project, reload);
      return h('div.card', {},
        h('div.row', {}, h('b.grow.clip', { title: f.path }, folderName(f.path)), pick),
        h('div.row', {}, h('span.dim.grow.clip', { title: f.path }, workLine([f]))),
        f.requests.length > 0 && h('span.dim.clip', { title: f.requests.join('\n') }, f.requests.at(-1)));
    };
    // After a folder moves to another project: its work goes with it.
    const reload = () => call('report', { day }).then(load).catch(console.error);
    const copy = async (text) => {
      if (!text) return toast('The entry is empty');
      await call('copy_text', { text }).then(() => toast('Copied', true)).catch(console.error);
    };
    copyAll.onclick = () => copy([
      ...tasks().filter(({ task }) => memos[task.id]).map(({ task }) => memos[task.id]),
    ].join('\n'));
    generate.onclick = async () => {
      generate.disabled = true;
      generate.textContent = 'Drafting…';
      try {
        const result = await call('generate_report', { day });
        rows = result.report.rows;
        unassigned = result.report.unassigned;
        memos = result.report.task_memos;
        if (!result.by_claude) toast('Not signed in to Claude: task titles were used instead of summaries. You can sign in in Settings.', true);
      } catch (e) {
        console.error(e);
      }
      paint();
    };
    call('report', { day }).then(load).catch(console.error);
    const shift = (n) => () => { ui.reportDay = addDays(day, n); draw(); };
    return [
      header(),
      h('div.row', {}, h('button.ghost', { onclick: shift(-1), ariaLabel: 'Previous day' }, '‹'),
        h('h1', {}, `Report: ${dayLong(day)}`),
        h('button.ghost', { onclick: shift(1), disabled: day >= ui.snap.today, ariaLabel: 'Next day' }, '›'),
        h('span.grow')),
      stepper,
      body,
      actions,
    ];
  },

  // The whole conversation; requests are typed into the deck's command line.
  transcript() {
    const a = ui.snap.assistant;
    const v = ui.snap.voice;
    const s = ui.snap.settings;
    const voiceNote = !s.voice ? 'Voice commands are off (Settings).'
      : v.error ? v.note
        : `Hold ${hotkeyLabel(s.voice_hotkey)} and speak${s.wake_word ? ', or say “Jarvis, …”' : ''}. ${v.ready ? '' : v.note}`;
    const log = h('div.scroll.chat', {},
      !a.turns.length && !a.busy && h('span.muted', {},
        'Tasks, notes, reminders, reports, your calendar, the web and your PC. Replies are spoken in English, with a Ukrainian translation. ' +
        'Anything hard to undo is asked first.'),
      a.turns.map(assistantTurn),
      a.busy && h('div.say', {}, a.steps.map((st) => h('div.steps-done', {}, `· ${st}…`)), h('span.muted', {}, 'Thinking…')),
      a.confirm && confirmBox(a.confirm),
      a.listening != null && listeningLine(a.listening));
    requestAnimationFrame(() => (log.scrollTop = log.scrollHeight));
    return [
      h('div.row', {}, h('h1.grow', {}, 'Transcript'),
        h('button.ghost', { onclick: () => invoke('new_conversation'), disabled: a.busy }, 'New conversation')),
      log,
      h('div.row', {}, h(`span.grow.clip${v.error ? '.bad-text' : '.dim'}`, { title: voiceNote }, voiceNote)),
    ];
  },
  inbox() {
    const inbox = ui.snap.inbox;
    const tab = ui.inboxTab || (inbox.suggestions.length ? 'suggested' : inbox.issues.length ? 'jira' : 'mail');
    const tabs = [['suggested', `Suggested · ${inbox.suggestions.length}`], ['jira', `Jira · ${inbox.issues.length}`], ['mail', `Mail · ${inbox.mail.length}`]];
    const open = (url) => call('open_link', { url });
    const none = (text) => h('div.muted', { style: 'padding:14px 0' }, text);
    const configured = inbox.status.jira || inbox.status.gmail || inbox.status.outlook || Object.values(inbox.secrets).some(Boolean);
    let body;
    if (tab === 'suggested') {
      body = inbox.suggestions.length ? inbox.suggestions.map((m) => suggestionCard(m, true))
        : none('No suggested tasks. New mail that asks you to do something shows up here.');
    } else if (tab === 'jira') {
      body = inbox.issues.length ? inbox.issues.map((i) => h('div.inbox-row', {},
        h('div.grow.col', { style: 'gap:2px;min-width:0' },
          h('div.row', {}, h('b.mono', {}, i.key), h('span.clip', { title: i.summary }, i.summary)),
          h('span.dim', {}, [i.project, i.status, i.priority, i.due && `due ${i.due}`].filter(Boolean).join(' · '))),
        h('button.ghost', { onclick: act(() => open(i.url)), title: 'Open in Jira' }, 'Open'),
        h('button', { onclick: act(async () => { await call('add_jira_issue', { key: i.key }); toast(`${i.key} is in today's missions`, true); }) }, '+ Mission')))
        : none(inbox.status.jira ? 'No open issues assigned to you.' : 'Jira is not set up yet: Settings → Connections.');
    } else {
      const label = { mail: '', suggested: 'Suggested', added: 'Added', dismissed: 'Dismissed', new: 'Reading…' };
      body = inbox.mail.length ? inbox.mail.map((m) => h('div.inbox-row', {},
        h('div.grow.col', { style: 'gap:2px;min-width:0' },
          h('div.row', {}, h('b.clip', { title: m.subject }, m.subject), label[m.state] && h('span.chip', {}, label[m.state])),
          h('span.dim.clip', {}, `${m.sender} · ${m.account === 'gmail' ? 'Gmail' : 'Outlook'} · ${m.at.slice(0, 16).replace('T', ' ')}`),
          h('span.muted.clip', {}, m.snippet.slice(0, 180))),
        h('button.ghost', { onclick: act(() => open(m.url)) }, 'Open')))
        : none('No unread mail of the last days yet.');
    }
    return [
      h('div.row', {},
        h('div.row.tabs', {}, tabs.map(([id, text]) => h(`button${tab === id ? '.primary' : '.ghost'}`, { onclick: () => { ui.inboxTab = id; draw(); } }, text))),
        h('span.grow'),
        inbox.status.checked && h('span.dim', {}, `Checked ${inbox.status.checked}`),
        h('button.ghost', { disabled: inbox.status.checking, onclick: act(() => call('check_inbox')) }, inbox.status.checking ? 'Checking…' : 'Check now')),
      !configured && none('Connect Jira, Gmail or Outlook in Settings → Connections.'),
      h('div.col.inbox-list', {}, body),
    ];
  },

  calendar() {
    const today = ui.snap.today;
    const monday = addDays(today, -((date(today).getDay() + 6) % 7));
    const from = ui.calFrom || monday;
    const cal = ui.cal;
    // A week is read again when another is asked for, or after 5 minutes (the server keeps the feeds 10).
    if (!ui.calLoading && (!cal || cal.from !== from || Date.now() - cal.at > 5 * 60e3)) {
      ui.calLoading = true;
      invoke('calendar_week', { from })
        .then((days) => (ui.cal = { from, at: Date.now(), days, error: null }),
          (e) => (ui.cal = { from, at: Date.now(), days: [], error: String(e) }))
        .finally(() => { ui.calLoading = false; if (ui.view === 'calendar') draw(); });
    }
    const shown = cal && cal.from === from ? cal : null;
    const time = (iso) => iso.slice(11, 16);
    const now = new Date();
    const move = (days) => () => { ui.calFrom = addDays(from, days); draw(); };
    const prepare = (e) => act(async () => {
      const place = e.location ? ` (${e.location})` : '';
      await invoke('ask_assistant', { text: `Prepare me for the meeting “${e.title}” on ${dayName(e.start.slice(0, 10))} at ${time(e.start)}${place}. ` +
        'Search the notes, tasks and projects for what relates to it (its words, the client\'s name), then tell me in at most five short ' +
        'spoken sentences what I should know going in. Do not ask me anything.' });
      toast('The assistant is preparing the brief', true);
    });
    const mission = (e, day) => act(async () => {
      const at = e.all_day ? '' : ` at ${time(e.start)}`;
      await call('add_task', { title: e.title, body: [`Calendar: ${dayShort(day)}${at}`, e.location, e.link].filter(Boolean).join('\n'), project: null, day });
      toast(`Added to the missions of ${dayName(day)}`, true);
    });
    const service = (url) => [['meet.google', 'Meet'], ['zoom.us', 'Zoom'], ['teams.', 'Teams'], ['webex', 'Webex']].find(([k]) => url.includes(k))?.[1] || '';
    const row = (e, day) => {
      // A video-call address as the place reads as its service.
      const place = /^https?:\/\//.test(e.location.trim()) ? service(e.location) : e.location;
      const end = new Date(e.end);
      const start = new Date(e.start);
      const state = e.all_day ? '' : end < now ? '.past' : start <= now ? '.live' : '';
      return h(`div.cal-event${state}`, {},
        h('span.cal-time.mono', {}, e.all_day ? 'All day' : `${time(e.start)}–${time(e.end)}`),
        h('div.grow.col', { style: 'gap:2px;min-width:0' },
          h('b.clip', { title: e.title }, e.title || '(no title)'),
          (place || e.calendar) && h('span.dim.clip', { title: e.location }, [place, e.calendar].filter(Boolean).join(' · '))),
        e.link && end >= now && h('button', { onclick: act(() => call('open_link', { url: e.link })), title: e.link }, `Join ${service(e.link)}`.trim()),
        !e.all_day && end >= now && h('button.ghost', { onclick: prepare(e), title: 'The assistant briefs you on what relates to it' }, 'Prepare'),
        day >= today && h('button.ghost', { onclick: mission(e, day), title: 'Add it to that day\'s missions' }, '+ Mission'));
    };
    const last = addDays(from, 6);
    const range = `${dayShort(from)} – ${dayShort(last)} ${date(last).toLocaleString('en', { month: 'short' })}`;
    let body;
    if (!shown) body = h('div.muted', { style: 'padding:14px 0' }, 'Reading the calendars…');
    else if (shown.error) body = h('div.muted', { style: 'padding:14px 0' }, shown.error);
    else body = shown.days.map((d) => h(`section.cal-day${d.day === today ? '.today' : ''}`, {},
      h('div.cal-head', {}, h('b', {}, dayName(d.day)),
        h('span.dim', {}, d.events.length ? `${d.events.length} event${d.events.length > 1 ? 's' : ''}` : 'Free')),
      d.events.map((e) => row(e, d.day))));
    return [
      h('div.row', {},
        h('button.ghost', { onclick: move(-7), title: 'The week before' }, '‹'),
        h('b', { style: 'min-width:170px;text-align:center' }, range),
        h('button.ghost', { onclick: move(7), title: 'The week after' }, '›'),
        from !== monday && h('button.ghost', { onclick: () => { ui.calFrom = null; draw(); } }, 'This week'),
        h('span.grow'),
        ui.calLoading && shown && h('span.dim', {}, 'Updating…'),
        h('button.ghost', { onclick: () => { ui.settingsTab = 'connections'; go('settings'); }, title: 'Calendar links are set in Settings → Connections' }, 'Calendars')),
      h('div.col.cal-list', {}, body),
    ];
  },

  notes() {
    const q = (ui.noteQuery || '').toLowerCase().split(/\s+/).filter(Boolean);
    const notes = ui.snap.notes.filter((n) => q.every((w) => `${n.title}\n${n.body}`.toLowerCase().includes(w)));
    const search = h('input', {
      value: ui.noteQuery || '', placeholder: 'Search notes', 'data-focus': '',
      oninput: (e) => { ui.noteQuery = e.target.value; draw(); },
    });
    const draft = h('textarea', {
      value: ui.noteDraft || '', rows: 2, placeholder: 'A new note: the first line is its title. Ctrl+Enter saves.',
      oninput: (e) => (ui.noteDraft = e.target.value),
      onkeydown: (e) => { if (e.key === 'Enter' && e.ctrlKey) { e.preventDefault(); saveNote(); } },
    });
    const saveNote = act(async () => {
      await call('add_note', { text: draft.value });
      ui.noteDraft = '';
    });
    const repeatLabel = { daily: 'every day', weekdays: 'on weekdays', weekly: 'every week', monthly: 'every month' };
    const when = (due) => {
      const [d, t] = due.split(' ');
      return d === ui.snap.today ? `Today ${t}` : `${dayShort(d)} ${t}`;
    };
    return [
      header(),
      h('div.scroll', { style: 'gap:12px' },
        h('section.group', {}, h('h2', {}, 'Reminders'),
          !ui.snap.reminders.length && h('span.dim.note', {}, 'None. Ask the assistant: “remind me tomorrow at 10 to call Frank”.'),
          ui.snap.reminders.map((r) => h('div.row', {},
            h('span.muted', { style: 'min-width:110px' }, when(r.due)),
            h('span.grow', {}, r.text, r.repeat && h('span.dim', {}, ` · ${repeatLabel[r.repeat] || r.repeat}`)),
            h('button.ghost', { title: 'Cancel reminder', onclick: act(() => call('cancel_reminder', { id: r.id })) }, '✕')))),
        h('section.group', {}, h('h2', {}, 'Notes'),
          search,
          !notes.length && h('span.dim.note', {}, q.length ? 'Nothing found.' : 'No notes yet. Write one below, or tell the assistant “note that…”.'),
          notes.map((n) => h('div.card', {},
            h('div.row', {}, h('b.grow', {}, n.title), h('span.dim', {}, dayShort(n.created.slice(0, 10))),
              h('button.ghost', { title: 'Copy', onclick: () => call('copy_text', { text: n.body ? `${n.title}\n${n.body}` : n.title }).then(() => toast('Copied', true)) }, 'Copy'),
              h('button.ghost', { title: 'Delete note', onclick: act(() => call('delete_note', { id: n.id })) }, '✕')),
            n.body && h('div.uk', { style: 'white-space:pre-wrap;user-select:text' }, n.body))))),
      draft,
      h('div.row', {}, h('span.grow'), h('button.primary', { onclick: saveNote }, 'Save note')),
    ];
  },

  // The library: useful things kept by the assistant, found by words, category, kind and tags.
  library() {
    const items = ui.snap.library;
    const q = (ui.libQuery || '').toLowerCase().split(/\s+/).filter(Boolean);
    const picked = ui.libTags || [];
    const count = (list) => list.reduce((m, k) => m.set(k, (m.get(k) || 0) + 1), new Map());
    const categories = [...count(items.map((i) => i.category).filter(Boolean))].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]));
    const kinds = [...count(items.map((i) => i.kind))].sort((a, b) => b[1] - a[1]);
    const shown = items.filter((i) => (!ui.libCategory || i.category === ui.libCategory)
      && (!ui.libKind || i.kind === ui.libKind)
      && picked.every((t) => i.tags.includes(t))
      && q.every((w) => `${i.title} ${i.summary} ${i.tags.join(' ')} ${i.url} ${i.source} ${i.category}`.toLowerCase().includes(w)));
    // Tags of what is shown, most used first; the picked ones always there.
    const tags = [...count(shown.flatMap((i) => i.tags))].sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]));
    picked.filter((t) => !tags.some(([k]) => k === t)).forEach((t) => tags.unshift([t, 0]));
    const toggleTag = (t) => { ui.libTags = picked.includes(t) ? picked.filter((x) => x !== t) : [...picked, t]; draw(); };
    const chip = (label, on, onclick, title) => h(`button.chip.lib-chip${on ? '.on' : ''}`, { onclick, title }, label);
    const search = h('input', {
      value: ui.libQuery || '', placeholder: 'Search the library', 'data-focus': '',
      oninput: (e) => { ui.libQuery = e.target.value; draw(); },
    });
    const add = h('input', {
      placeholder: 'A link or a Telegram @channel, then Enter: the assistant reads it and keeps what is useful',
      onkeydown: (e) => {
        const v = e.target.value.trim();
        if (e.key !== 'Enter' || !v) return;
        askAssistant(`Look at ${v} and save what is useful from it to my library.`);
        e.target.value = '';
        toast('The assistant is reading it', true);
      },
    });
    const filtered = Boolean(ui.libCategory || ui.libKind || picked.length || q.length);
    const card = (i) => h('div.card.lib-card', {},
      h('div.row', {},
        h('button.link.grow.clip', { title: i.url, onclick: act(() => call('open_link', { url: i.url })) }, h('b', {}, i.title)),
        h('span.chip', {}, i.kind),
        i.meta && h('span.dim', {}, i.meta),
        h('button.ghost', { title: 'Copy the link', onclick: () => call('copy_text', { text: i.url }).then(() => toast('Copied', true)) }, 'Copy'),
        h('button.ghost', { title: 'Remove from the library', onclick: act(() => call('delete_library_item', { id: i.id })) }, '✕')),
      i.summary && h('div.lib-summary', {}, i.summary),
      h('div.lib-chips', {},
        i.category && chip(i.category, ui.libCategory === i.category, () => { ui.libCategory = ui.libCategory === i.category ? '' : i.category; draw(); }, 'Category'),
        i.tags.map((t) => chip(`#${t}`, picked.includes(t), () => toggleTag(t))),
        h('span.grow'),
        h('span.dim', {}, [i.source && `from ${i.source}`, dayShort(i.added.slice(0, 10))].filter(Boolean).join(' · '))));
    return [
      header(),
      h('div.row', {}, search, filtered && h('button.ghost', { onclick: () => { ui.libQuery = ''; ui.libCategory = ''; ui.libKind = ''; ui.libTags = []; draw(); } }, 'Clear')),
      items.length > 0 && h('div.lib-chips', {},
        chip(`All · ${items.length}`, !ui.libCategory, () => { ui.libCategory = ''; draw(); }),
        categories.map(([c, n]) => chip(`${c} · ${n}`, ui.libCategory === c, () => { ui.libCategory = ui.libCategory === c ? '' : c; draw(); }))),
      items.length > 0 && h('div.lib-chips', {},
        kinds.map(([k, n]) => chip(`${k} · ${n}`, ui.libKind === k, () => { ui.libKind = ui.libKind === k ? '' : k; draw(); })),
        h('span.lib-sep'),
        tags.slice(0, 40).map(([t, n]) => chip(n ? `#${t} ${n}` : `#${t}`, picked.includes(t), () => toggleTag(t)))),
      h('div.scroll', { style: 'gap:8px' },
        !items.length && h('span.dim.note', {}, 'Nothing kept yet. Paste a link or a Telegram channel below, or tell the assistant ' +
          '“look at @channel and save the useful tools to my library”.'),
        items.length > 0 && !shown.length && h('span.dim.note', {}, 'Nothing matches.'),
        filtered && shown.length > 0 && h('span.dim', {}, `${shown.length} of ${items.length}`),
        shown.slice(0, 200).map(card)),
      add,
    ];
  },

  meeting() {
    const s = meeting.status;
    const toggle = h(s.running ? 'button' : 'button.primary', {
      'data-focus': '',
      onclick: act(async () => {
        toggle.disabled = true;
        if (s.running) await call('stop_meeting');
        else {
          meeting.lines = [];
          meeting.partial = null;
          await call('start_meeting');
        }
      }),
    }, s.running ? 'End meeting' : 'Start meeting');
    return [
      header(),
      h('div.row', {}, h('h1', {}, 'Meeting: EN → UA subtitles and UA → EN pause'), h('span.grow'), toggle),
      meeting.status.note && h('div.row', {}, meetingNote()),
      s.running ? subtitles(200)
        : h('div.col.grow', {}, h('span.muted', {},
          'The assistant listens to the default output device, that is, what others say on the call, and shows the translation. ' +
          'Subtitles stay visible when the window is inactive. Starting takes a few seconds: the models load into the GPU.')),
      pauseCard(),
      h('div.row', {}, ui.snap.meeting.gate.on
        ? h('span.dim.grow', {}, `Hold ${hotkeyLabel(ui.snap.settings.voice_hotkey)}: the call cannot hear you, and the assistant translates your Ukrainian into English.`)
        : h('span.bad.grow', {}, ui.snap.meeting.gate.note)),
    ];
  },

  settings() {
    const s = { ...ui.snap.settings };
    const save = act(async () => { await call('save_settings', { settings: s }); toast('Saved', true); });
    const hotkey = (field) => {
      const input = h('input', {
        value: hotkeyLabel(s[field]),
        readOnly: true,
        onfocus: () => (input.value = 'Press a key combination…'),
        onblur: () => (input.value = hotkeyLabel(s[field])),
        onkeydown: (e) => {
          if (['Tab', 'Escape'].includes(e.key)) return;
          e.preventDefault();
          e.stopPropagation();
          if (['Control', 'Alt', 'Shift', 'Meta'].includes(e.key)) return;
          const mods = [e.ctrlKey && 'Ctrl', e.altKey && 'Alt', e.shiftKey && 'Shift'].filter(Boolean);
          const fkey = /^F\d+$/.test(e.code);
          if (!fkey && !e.ctrlKey && !e.altKey) return toast('Use Ctrl or Alt, or a key from F1 to F24');
          s[field] = [...mods, e.code].join('+');
          input.blur();
          save();
        },
      });
      return input;
    };
    // Device lists come from Windows on each visit to the settings.
    const select = (field, defaultLabel) => h('select', { onchange: (e) => { s[field] = e.target.value; save(); } },
      h('option', { value: s[field] }, s[field] || defaultLabel));
    const devices = { mic: select('mic_device', 'Default'), cable: select('cable_device', 'CABLE Input') };
    call('audio_devices').then((d) => {
      const fill = (el, names, field, first) => el.replaceChildren(
        ...(first ? [h('option', { value: '', selected: !s[field] }, first)] : []),
        ...names.map((n) => h('option', { value: n, selected: s[field] && n.includes(s[field]) }, n)));
      fill(devices.mic, d.inputs.filter((n) => !/cable/i.test(n)), 'mic_device', 'Default');
      fill(devices.cable, d.outputs.filter((n) => /cable/i.test(n)), 'cable_device');
      if (!devices.cable.options.length) devices.cable.append(h('option', { value: s.cable_device }, 'VB-Cable not found'));
    }).catch(console.error);
    const keyInput = h('input', { type: 'password', placeholder: 'sk-ant-…', autocomplete: 'off' });
    if (ui.auth === undefined) loadAuth();
    const slider = (field, cssVar) => {
      const input = h('input', {
        type: 'range', min: 20, max: 100, value: s[field],
        oninput: () => document.documentElement.style.setProperty(cssVar, input.value / 100),
        onchange: () => { s[field] = Number(input.value); save(); },
      });
      return input;
    };
    const section = (title, note, ...body) => h('section.group', {}, h('h2', {}, title), note && h('span.dim.note', {}, note), ...body);
    // Tabs: each a list of sections, drawn only when chosen.
    const tabs = [
      ['general', 'General', () => [
        section('Hotkeys', 'Click a field and press the new combination.',
          h('div.row', {}, h('label.col.grow', {}, 'Activate window', hotkey('toggle_hotkey')),
            h('label.col.grow', {}, 'Task from clipboard', hotkey('quick_hotkey')),
            h('label.col.grow', { title: 'In the Meeting mode or during subtitles: the call hears silence and your Ukrainian is translated into English. Otherwise: a voice command.' },
              'Voice command · meeting translation (hold)', hotkey('voice_hotkey')))),
        section('Voice', 'Speech recognition runs on this PC (about 1.6 GB of video memory while on). Replies are spoken in English.',
          h('label.row', {}, h('input', { type: 'checkbox', checked: s.voice, onchange: (e) => { s.voice = e.target.checked; save(); } }),
            `Voice commands: hold ${hotkeyLabel(s.voice_hotkey)} and speak`),
          h('label.row', {}, h('input', { type: 'checkbox', checked: s.wake_word, disabled: !s.voice, onchange: (e) => { s.wake_word = e.target.checked; save(); } }),
            'Also listen for “Jarvis, …” all the time (uses the microphone continuously)'),
          h('label.row', {}, h('input', { type: 'checkbox', checked: s.sound_cues, onchange: (e) => { s.sound_cues = e.target.checked; save(); } }),
            'Sound cues: when listening starts and ends, a question waits, a protocol finishes, the mode changes'),
          s.voice && h(`span.note${ui.snap.voice.error ? '.bad-text' : '.dim'}`, {}, ui.snap.voice.note || 'Starting…'),
          h('label.col', {}, 'I speak to the assistant in',
            h('select', { onchange: (e) => { s.voice_language = e.target.value; save(); } },
              [['uk', 'Ukrainian (English names and words still work)'], ['en', 'English'], ['auto', 'Both: the surer reading wins']]
                .map(([v, label]) => h('option', { value: v, selected: s.voice_language === v }, label)))),
          h('div.row', {},
            h('label.col.grow', {}, 'The assistant’s voice',
              h('select', { onchange: (e) => { s.tts_voice = e.target.value; save(); } },
                [['en_GB-alan-medium', 'Alan, British (Piper)'], ['en_GB-northern_english_male-medium', 'Northern English (Piper)'], ['windows', 'Windows voice']]
                  .map(([v, label]) => h('option', { value: v, selected: s.tts_voice === v }, label)))),
            h('button.ghost', { onclick: () => invoke('test_voice') }, 'Test voice')),
          s.tts_voice !== 'windows' && (() => {
            const value = h('span.dim', {}, `${s.voice_effect}%`);
            const input = h('input', {
              type: 'range', min: 0, max: 100, step: 5, value: s.voice_effect,
              oninput: () => (value.textContent = `${input.value}%`),
              // Saved, then a sample with the new strength.
              onchange: act(async () => {
                s.voice_effect = Number(input.value);
                await call('save_settings', { settings: s });
                invoke('test_voice');
              }),
            });
            return h('label.col', {}, h('div.row', {}, h('span.grow', {}, 'Machine effect (metallic tone and chorus; 0: a plain voice)'), value), input);
          })()),
        section('Claude', 'Writes the daily report entries.',
          claudeLogin(),
          h('div.col', {}, h('label', {}, 'Or a Claude API key (kept in Windows Credential Manager)'),
            h('div.row', {}, keyInput, h('button', { onclick: act(async () => {
              await call('set_api_key', { key: keyInput.value });
              toast(keyInput.value.trim() ? 'Key saved' : 'Key removed', true);
              loadAuth();
            }) }, 'Save')))),
        section('HUD and subtitles', 'The HUD (the core, the mode, the air raid shield and icons for what waits) and the meeting subtitles ' +
          'stay on top of everything, semi-transparent, and the mouse passes through them.',
          h('div.row', {},
            h('label.col.grow', {}, 'HUD corner', h('select', { onchange: (e) => { s.hud_corner = e.target.value; save(); } },
              [['top-right', 'Top right'], ['top-left', 'Top left'], ['bottom-right', 'Bottom right'], ['bottom-left', 'Bottom left']]
                .map(([v, label]) => h('option', { value: v, selected: s.hud_corner === v }, label)))),
            h('label.col.grow', {}, 'HUD monitor', h('select', { onchange: (e) => { s.hud_monitor = e.target.value; save(); } },
              h('option', { value: '', selected: !s.hud_monitor }, 'Main monitor'),
              ui.snap.monitors.map((m, i) => h('option', { value: m, selected: s.hud_monitor === m }, `Monitor ${i + 1} · ${m.replace(/^\\\\.\\/, '')}`))))),
          h('label.col', {}, 'Opacity of the HUD and subtitles', slider('opacity', '--opacity')),
          h('div.row', {},
            h(`button${ui.layout ? '.primary' : ''}`, { onclick: () => call('set_layout', { on: !ui.layout }).catch(console.error) },
              ui.layout ? 'Done' : 'Move and resize the subtitles'),
            ui.layout && h('span.dim.grow', {}, 'Drag the subtitles window with the mouse; its edges resize it. During a call it moves to the call’s monitor.')),
          h('label.row', {}, h('input', { type: 'checkbox', checked: s.show_in_capture,
            onchange: (e) => { s.show_in_capture = e.target.checked; save(); } }),
            'Show Sidekick windows when sharing the screen')),
      ]],
      ['work', 'Work', () => [
        section('Automation', 'Tasks follow Claude Code work by themselves: a ticket worked on becomes a task in progress, ' +
          'and folders named like a project are linked to it.',
          h('div.row', {},
            h('label.col', {}, 'Write the report every day at', h('input', {
              value: s.report_time, placeholder: 'e.g. 18:30, empty: never', style: 'width:180px',
              onchange: (e) => { s.report_time = e.target.value.trim(); save(); },
            })),
            h('label.col', {}, 'Morning briefing on work days at', h('input', {
              value: s.briefing_time, placeholder: 'e.g. 09:00, empty: never', style: 'width:180px',
              onchange: (e) => { s.briefing_time = e.target.value.trim(); save(); },
            })),
            h('label.col', { title: 'Sidekick asks first: say yes to close the work apps and go off duty' }, 'Offer to shut down at', h('input', {
              value: s.shutdown_time, placeholder: 'e.g. 18:00, empty: never', style: 'width:180px',
              onchange: (e) => { s.shutdown_time = e.target.value.trim(); save(); },
            })),
            h('span.grow'),
            h('button.ghost', { onclick: act(async () => { await call('update_work_items'); toast('Work items updated', true); }) }, 'Update work items now'))),
        section('Projects', 'New ones are added when you create a task.',
          h('div.col', { style: 'gap:2px' }, ui.snap.projects.map((p) => h('div.row', {}, h('span.grow.clip', {}, projectLabel(p.id)),
            h('button.ghost', { onclick: act(() => call('archive_project', { id: p.id })) }, 'Archive'))))),
        section('Claude Code folders', 'Which project the work in each folder counts towards. ✕: forget it, and the report asks again.',
          folderLinks()),
      ]],
      ['apps', 'Apps', () => [
        section('Startup and work apps', '“Start work” opens these apps, “Finish work” and Chill close them.',
          workAppsSettings(s, save)),
        section('Evening apps', 'Chill and Mix open these. Chill also closes the work apps; Mix keeps them.',
          appList(s, 'evening_apps', save)),
        section('Always open', 'Opened with the work and the evening apps and never closed with them. Only Shutdown, which turns the PC off, closes them.',
          appList(s, 'always_apps', save)),
      ]],
      ['connections', 'Connections', () => [
        section('Calendar', 'Private iCal links, one per line; the Calendar module shows them by week. Google Calendar: calendar.google.com → ' +
          '⚙ Settings → under “Settings for my calendars” the calendar → Integrate calendar → “Secret address in iCal format” (each calendar has its own). ' +
          'Outlook: Settings → Calendar → Shared calendars → Publish → ICS. A spoken heads-up comes 5 minutes before each event.',
          h('textarea', { value: s.calendar_urls, rows: 2, placeholder: 'https://calendar.google.com/calendar/ical/…/basic.ics',
            onchange: (e) => { s.calendar_urls = e.target.value; save(); } })),
        section('Jira and mail', 'Your open Jira issues show in Inbox. New unread mail is read by Claude, and what asks you to do something becomes a suggested task to add or dismiss. ' +
          'Mail is only read, never marked read or changed. Tokens and passwords are kept in Windows Credential Manager.',
          inboxSettings(s, save)),
        section('Limits', 'The deck shows Claude Code\'s plan limits (5 hours and the week) and the Claude API\'s rate limits. ' +
          'Claude Code gives its limits only to its status line, so Sidekick becomes that command: your current status line still shows ' +
          '(Sidekick runs it), and your Claude Code settings are backed up first. Pro, Max and Ultra plans only.',
          h('div.row', {},
            h('span.grow', {}, deck.status?.limits?.connected ? 'Connected to Claude Code.' : 'Not connected.'),
            deck.status?.limits?.connected
              ? h('button.ghost', { onclick: act(async () => { await call('disconnect_claude_limits'); toast('Your previous status line is back', true); }) }, 'Disconnect')
              : h('button', { onclick: act(async () => { await call('connect_claude_limits'); toast('Connected: limits show after Claude Code\'s next reply', true); }) }, 'Connect Claude Code'))),
        section('claude.ai chats', 'Chats on claude.ai (browser and desktop app) are read from the data export: ' +
          'claude.ai → Settings → Privacy → Export data sends a link to a data-….zip. The newest one in the folder below is used.',
          h('label.col', {}, 'Folder with the export', h('input', { value: s.chats_dir, placeholder: 'Downloads',
            onchange: (e) => { s.chats_dir = e.target.value.trim(); save(); } })),
          (() => { const el = h('span.dim.note', {}, 'Looking…'); call('chats_status').then((t) => (el.textContent = t)).catch(() => {}); return el; })(),
          h('label.row', {}, h('input', { type: 'checkbox', checked: s.chats_export_weekly, onchange: (e) => { s.chats_export_weekly = e.target.checked; save(); } }),
            'Every week, have Claude Code request and download a new export in Chrome'),
          h('div.row', {}, h('span.grow'),
            h('button.ghost', { onclick: act(async () => { await call('request_chats_export'); toast('Claude Code is requesting the export in Chrome. It takes about 15 minutes.', true); }) },
              'Request an export now'))),
      ]],
      ['meetings', 'Meetings', () => [
        section('Meetings', 'EN → UA subtitles and UA → EN pause mode.',
          h('label.col', {}, 'Models folder',
            h('input', { value: s.models_dir, placeholder: ui.snap.meeting.default_models_dir,
              onchange: (e) => { s.models_dir = e.target.value; save(); } }),
            h('span.dim', {}, 'Needs ggml-large-v3-turbo.bin, ggml-silero-v6.2.0.bin and the folders opus-mt-tc-big-en-zle, opus-mt-tc-big-zle-en.')),
          h('div.row', {}, h('label.col.grow', {}, 'Microphone', devices.mic), h('label.col.grow', {}, 'Virtual cable', devices.cable)),
          h(ui.snap.meeting.gate.on ? 'span.dim' : 'span.bad', {}, ui.snap.meeting.gate.on
            ? `Audio goes ${ui.snap.meeting.gate.note}. In your call app, choose “CABLE Output” as the microphone.`
            : ui.snap.meeting.gate.note)),
      ]],
    ];
    const tab = tabs.find(([id]) => id === ui.settingsTab) || tabs[0];
    return [
      h('div.settings', {},
        h('nav.settings-tabs', { ariaLabel: 'Settings' },
          tabs.map(([id, label]) => h(`button.settings-tab${tab[0] === id ? '.on' : ''}`, { onclick: () => { ui.settingsTab = id; draw(); } }, label)),
          h('span.grow'),
          h('button.ghost.settings-quit', { onclick: () => invoke('quit') }, 'Quit Sidekick')),
        h('div.scroll.settings-body', { style: 'gap:12px' }, tab[2]())),
    ];
  },
};

// Esc closes a menu or a form back to its list, then a module back to home. The deck is a window:
// Esc never hides it (✕ or the hotkey does). A clipboard task, summoned over another app, goes back to it.
function escape() {
  if (closeMoveMenu()) return;
  if (ui.view === 'start') return go('deck'); // the start protocol is only for the launch
  if (['edit', 'ai'].includes(ui.view) || (ui.view === 'quick' && ui.draft?.from === 'ai')) {
    ui.draft = null;
    return go('tasks');
  }
  if (ui.view === 'quick') {
    ui.draft = null;
    ui.view = 'deck';
    return invoke('deactivate').catch(console.error);
  }
  if (ui.view !== 'deck') go('deck');
}

document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape') escape();
});

// Only views that show subtitles are redrawn: elsewhere a redraw would drop what is being typed.
const showsSubtitles = () => (CONTROL ? ui.view === 'meeting' : ROLE === 'meeting');

listen('subtitle', ({ payload }) => {
  if (payload.type === 'partial') meeting.partial = { en: payload.en, uk: payload.uk };
  else {
    meeting.partial = null;
    if (payload.en) meeting.lines.push({ en: payload.en, uk: payload.uk });
  }
  if (ui.snap && showsSubtitles()) draw();
});

listen('pause', ({ payload }) => {
  pause.held = payload.held;
  pause.meeting = payload.meeting;
  if (payload.held) pause.partial = null;
  if (ui.snap && showsSubtitles()) draw();
});

listen('said', ({ payload }) => {
  const said = { uk: payload.uk, en: payload.en };
  if (payload.partial) {
    if (pause.held) pause.partial = said;
  } else {
    pause.partial = null;
    pause.last = { ...said, at: Date.now() };
    if (payload.uk) meeting.lines.push({ me: true, ...said });
    // Hide the card once it has been on screen long enough.
    setTimeout(() => { if (ui.snap && showsSubtitles()) draw(); }, PAUSE_SHOWN_MS + 100);
  }
  if (ui.snap && showsSubtitles()) draw();
});

listen('assistant', ({ payload }) => {
  if (!ui.snap) return;
  const before = ui.snap.assistant;
  const last = payload.turns.at(-1);
  if (payload.turns.length && (!before || before.turns.at(-1)?.text !== last.text)) {
    ui.turnSeenAt = Date.now();
    if (last.error) deck.errorAt = Date.now();
    // The card goes away by itself.
    if (ROLE === 'tasks') setTimeout(() => ui.snap && draw(), CARD_SHOWN_MS + 100);
  }
  ui.snap.assistant = payload;
  if (ROLE === 'tasks') draw();
  if (CONTROL && deck.shell) {
    if (ui.view === 'transcript') draw();
    else {
      if (HOME_VIEWS.includes(ui.view)) paintHome();
      paintActivity();
      paintCore();
      // A question to answer takes the keyboard.
      const yes = payload.confirm && ui.active && deck.shell.home.querySelector('[data-focus]');
      if (yes) yes.focus();
    }
  }
});

listen('voice_status', ({ payload }) => {
  if (!ui.snap) return;
  ui.snap.voice = payload;
  if (CONTROL && deck.shell) paintStatus();
  if (CONTROL && ['transcript', 'settings'].includes(ui.view) && !document.activeElement?.matches('input, textarea')) draw();
});

listen('meeting_status', ({ payload }) => {
  meeting.status = payload;
  if (!payload.running) meeting.partial = null;
  if (CONTROL && deck.shell && ui.snap) { paintNav(); paintStatus(); }
  if (ui.snap && showsSubtitles()) draw();
});

listen('active', async ({ payload }) => {
  ui.active = payload.active;
  if (CONTROL) {
    deckPolling(payload.active);
    if (payload.active) deckBoot();
  }
  if (payload.active && payload.view === 'quick') {
    const draft = await call('clipboard_draft').catch(() => ({ title: '', body: '' }));
    await refresh().catch(console.error);
    const last = ui.snap.projects[0];
    ui.draft = { ...draft, project: last ? last.id : null, day: ui.snap.today };
    ui.view = 'quick';
    return draw();
  }
  // Shown again, the window keeps what was open; only an unplanned day opens on today's missions.
  if (payload.view) ui.view = payload.view;
  else if (payload.active && ui.view === 'deck' && ui.snap && ui.snap.plan_due) {
    ui.view = 'tasks';
    ui.day = ui.snap.today;
  }
  refresh().catch(console.error);
});

// The microphone's loudness while a command is listened to: the Core and the HUD's dot follow it.
let micQuiet = 0;
// A reply starts (or stops) being spoken: the Core pulses with its words (deck.js).
listen('speech', ({ payload }) => {
  speechBeats(payload);
  if (!ui.snap) return;
  if (CONTROL && deck.shell) paintCore();
  else if (!CONTROL) draw();
});

listen('mic_level', ({ payload }) => {
  document.documentElement.style.setProperty('--mic', String(payload));
  clearTimeout(micQuiet);
  micQuiet = setTimeout(() => document.documentElement.style.setProperty('--mic', '0'), 250);
});

listen('mode', ({ payload }) => {
  if (!ui.snap) return;
  ui.snap.mode = payload;
  if (CONTROL && deck.shell) paintModes();
  else draw();
});

listen('protocol', ({ payload }) => {
  if (!ui.snap) return;
  ui.snap.protocol = payload;
  if (CONTROL && deck.shell) paintLeft();
  else if (ROLE === 'tasks') draw();
});

// A protocol shows its result in a module of the deck (the debrief: the report).
listen('open_view', ({ payload }) => {
  if (CONTROL && ui.active && ui.snap) go(payload);
});

listen('layout', ({ payload }) => {
  ui.layout = payload.on;
  if (ui.snap && (!CONTROL || ui.view === 'settings')) draw();
});

// The control window changed tasks or settings: the others show it.
if (!CONTROL) listen('changed', () => refresh().catch(console.error));
// The HUD empties itself while the deck window is in front (it would cover it and shows the same).
if (ROLE === 'tasks') listen('deck_focus', ({ payload }) => {
  if (ui.deckFocused === payload) return; // a redraw restarts the pods' entrance
  ui.deckFocused = payload;
  if (ui.snap) draw();
});
// The deck shows changes made elsewhere (the inbox check, the assistant…) too, but not while a form is being
// typed in: a redraw would drop the text. The command line is kept across redraws.
if (CONTROL) listen('changed', () => {
  const el = document.activeElement;
  const typing = el && (el.tagName === 'TEXTAREA' || (el.tagName === 'INPUT' && !['checkbox', 'radio'].includes(el.type)))
    && !el.classList.contains('command');
  if (!typing) refresh(false).catch(console.error);
});

// Midnight: tasks carry over and the summary changes even if nobody touches the window.
setInterval(() => { if (!CONTROL || !ui.active) refresh().catch(console.error); }, 60_000);
// The HUD's clock and countdowns.
if (ROLE === 'tasks') setInterval(() => ui.snap && draw(), 15_000);
refresh().catch(console.error);
