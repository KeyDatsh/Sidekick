# Sidekick redesign: a Jarvis-class HUD

Concept canvas: https://claude.ai/artifact/XNA3mHs6KHMVkQwSTbsPgR
- 01 Command Deck
- 02 Ambient HUD
- 03 Brief

This file is the context for designing it further.

## The idea

Sidekick today is three windows of lists and buttons with an assistant tab on the side. The redesign turns it inside out.

The assistant is the product, and everything else is something it shows. One living **Core** sits at the centre, with two layers around it:

- **Ambient HUD.** A click-through, always-on-top layer of small "pods" over the desktop. Each pod appears only while it matters:
  - status: clock, current mission, next event, day progress;
  - reminders, until done;
  - the listening bar while the user speaks;
  - the subtitle band in meetings.
- **Command Deck.** A full-screen translucent dashboard, summoned by the hotkey or by "Jarvis" and gone on Esc. The Core is in the centre with the conversation under it. Around it:
  - Missions (today's tasks);
  - a 24-hour Timeline;
  - Memory;
  - Operations (Claude Code sessions);
  - Systems (CPU, GPU, VRAM, mic);
  - Activity log;
  - a command line.

The user stops managing the app. It runs **protocols** and asks only to **authorize** what is hard to undo.

## What exists today (code in `app/`)

The app is Tauri v2 with a plain-JS UI (`ui/main.js`, `ui/style.css`). The backend is Rust.

| Area | Today |
|---|---|
| Windows | Three windows by label: `tasks` (see-through, click-through, today's tasks), `control` (hotkey, focus, all views), `meeting` (subtitles). Sizes and positions are saved per window. |
| Tasks | Day lists, drag to reorder, carry-over, projects/clients. AI drafting from free text. Tasks are created automatically from Claude Code tickets (`jobs.rs`, every 10 min). |
| Report | Three steps: map Claude Code folders to projects, generate per-task client summaries (Claude), finish work. Can also run on its own at a set time. |
| Assistant | `agent.rs`: Claude Opus 5.6 with tools for tasks, projects, day report, notes, reminders, calendar, web search/fetch and PC control. Replies in English with a Ukrainian translation. Confirmations are spoken yes/no. |
| Voice | Hold Ctrl+Alt+J (push-to-talk) or the optional wake word "Jarvis". Recognition is Whisper large-v3-turbo on the GPU, read in both EN and UK, and Claude picks the reading. Speech is Piper, a British voice ("Alan"), with an adjustable "machine" effect. |
| Notes and reminders | Notes with search; reminders with repeats, spoken with a chime. |
| Meetings | Live EN→UK subtitles; hold-to-speak pause mode (UK→EN through a virtual cable). |
| Calendar | Private iCal links (Google, Outlook); spoken heads-up 5 min before an event. |
| PC control | Open apps, sites and files; windows; keys; media; UI Automation; screenshot plus click; PowerShell. Risky actions need a yes. |
| claude.ai chats | Read from the data export zip; Claude Code with Chrome can request the export. |

## What changes

| Area | Redesign |
|---|---|
| Windows | **Two layers instead of three windows:** the Ambient HUD (merges `tasks` and `meeting`) and the Command Deck (replaces `control`). |
| Starting and ending the day | **Protocols instead of buttons:** Morning briefing, Start work (opens the work apps and gives the briefing), Focus 50, Meeting prep, Debrief (the report, read aloud and approved by voice), Shutdown. |
| Tasks | **Missions instead of task lists.** Created from Claude Code, claude.ai chats and speech; status comes from activity. |
| Modes | Work, Focus, Meeting, Off duty. Each mode sets what the HUD shows and whether reminders wait. |
| Assistant output | Arrives as **cards** (a mission added, the debrief, an authorization), not chat bubbles. |
| Accountability | An **Activity log** of every action, with undo where possible. |

## The Core's states

| State | Colour and motion |
|---|---|
| Idle | Cyan; slow rings and a breathing glow. |
| Listening | Waveform follows the mic level. |
| Thinking | Rings spin faster; the current step is shown. |
| Speaking | Pulses with the voice. |
| Authorize | Amber; shows exactly what will run; waits for yes or no. |
| Alert | Red; something failed or is due now. |

## Visual system

- **Colour:**

  | Token | Hex | Use |
  |---|---|---|
  | Void | `#03060A` | ground |
  | Core | `#4FD8FF` | the assistant, live things |
  | Text | `#E8F8FF` | text |
  | Label | `#8FB4C9` | labels |
  | Authorize | `#FFB547` | needs you |
  | Alert | `#FF6B5E` | failures only |

- **Type:**
  - Rajdhani for uppercase, tracked labels;
  - JetBrains Mono for numbers and the log;
  - Inter for every sentence.
- **Lines:**
  - 1 px lines; corner brackets instead of boxed cards;
  - a faint 40 px grid;
  - glow only on what is live.
- **Motion:**
  - rings rotate at different speeds;
  - panels assemble line by line on summon (about 400 ms);
  - everything stops under Reduce Motion.
- **Sound:**
  - a rising tone when listening starts;
  - a click when done;
  - two low notes for authorize.
- **References:** the film-interface (FUI) language of studios such as Cantina Creative, Perception and Territory Studio, used as a style, not copied. Readability wins over spectacle.

## Constraints for the design

- **Windows 11 desktop.** The HUD is click-through and must not cover work; its opacity is adjustable.
- **Readable at a glance.**
  - Text needs at least 4.5:1 contrast on the dark ground, even small labels.
  - The UI copy is English; the Ukrainian translation sits under each reply.
- **The Deck takes focus and closes on Esc.** The HUD never takes focus.
- **Performance:** CSS/SVG animations only, no heavy WebGL. The GPU is busy with Whisper.
- **Kept state:** the backend already emits the state the UI needs (`assistant`, `voice_status`, `subtitle`, `said`, `changed` events).

## Progress

**Stage 1 — Core and Deck: done (2026-12-22).** The control window is now the Command Deck.
- **Window.** Full-screen on the work area of the monitor the mouse is on. Summoned by the hotkey, gone on Esc. It plays a short boot animation each time.
- **Top bar.** Modules: Deck (home), Missions, Debrief, Memory, Transcript, Meeting, Config. Clock and date.
- **Left column.**
  - Missions: today's tasks; check them off in place.
  - Timeline: the 24-hour calendar bar with countdowns.
  - Memory: the next reminders and the latest notes.
- **Centre.** The Core, with six states:
  - idle;
  - listening;
  - thinking, with live steps;
  - speaking, timed from the Piper WAV;
  - authorize, amber, with the script shown and Yes/No buttons;
  - alert, after a failed reply.

  Under the Core: the last exchange in English with Ukrainian beneath, or the greeting and briefing. At launch, the start-work protocol.
- **Right column.**
  - Operations: today's Claude Code folders, with their last request, time worked and "active now".
  - Systems: CPU, RAM, GPU and VRAM via `nvidia-smi`; the voice and meeting state.
  - Activity log: the assistant's steps. A step the user declined reads "Cancelled (you said no)".
- **Command line** at the bottom, with Quiet, New and Esc.
- **Older views.** They open as modules in the centre, restyled to the HUD.
- **Code.**
  - `ui/deck.js`;
  - the deck section of `ui/style.css`;
  - `src/deck.rs` (`deck_status`);
  - `tts::speaking()`;
  - `work::Folder::last_active`.
- **Fonts.** Rajdhani and JetBrains Mono are bundled in `ui/fonts` (SIL OFL).

**Stages 2–3 — Ambient HUD, modes and protocols: done (2026-12-22).**
- **Backend.** `src/protocols.rs`, from the `hud-redesign` branch.
  - Modes: Work, Focus (50 minutes; reminders wait), Meeting (set while a meeting runs, then back), Off duty.
  - Six protocols: Morning briefing, Start work, Focus 50, Meeting prep, Debrief, Shutdown. Each runs its steps on its own thread and reports them through the `protocol` event.
  - The assistant can run these through the `set_mode` and `run_protocol` tools.
- **The HUD.** The `tasks` window is docked to a corner of the chosen monitor, at full work-area height. Its page (`ui/hud.js`) stacks pods from the docked edge:
  - status: Core dot, progress ring, clock, mode or focus countdown, the mission in progress, the next event;
  - the assistant: listening, working, an authorization, or the latest reply for a while;
  - the protocol running, with its steps;
  - reminders due within the hour;
  - missions, in work mode only.
  
  Focus trims the HUD to the status pod. Off duty shows only the status and the assistant.
- **Deck.** Mode switches in the top bar; a Protocols panel in the left column, which shows the steps of the one running.
- **Config.** "HUD and subtitles" sets the HUD corner and monitor and the opacity. Layout mode now moves only the subtitles, which follow the call's monitor.

**Stage 4 — sound and time: done (2026-12-23).**
- **Sound cues** (`src/cues.rs`). Seven short synthesized tones: listen, heard, authorize, done, error, mode, alert. Reminders use the alert tone instead of the Windows beep.
  - They are played by the voice's own thread, so a cue never cuts off a reply, and a reply cuts off a cue.
  - On by default; turned off under Config → Voice.
- **Mic-reactive Core.** While listening, the speech worker sends the microphone's loudness (`mic_level`, about 14 times a second). The Core's glow and waveform and the HUD's dot follow it.
- **Morning briefing on time.** Config → Automation sets the time. It runs Monday to Friday, once a day, until noon if the PC wakes later.

**Stage 5 — control: done (2026-12-23).**
- **"Stop".** Said or typed on its own ("stop", "cancel", "never mind", «стоп», «досить»…), it never goes to Claude. It ends whatever is running:
  - the request under way, before its next round or tool;
  - the protocol running, before its next step (marked "Stopped" in amber);
  - the voice.

  The Deck's Quiet button became Stop, and a running protocol has its own Stop button.
- **Shutdown on time.** Config → Automation, "Offer to shut down at". On work days, after that hour, Sidekick asks once: only "yes" closes the work apps and goes off duty; no answer is no.
- **The mode's colour.** The Core, the Deck and the HUD's dot take the mode's colour: Work cyan, Focus violet, Meeting teal, Off duty steel. An authorization (amber) or an alert (red) still wins. Off duty and idle, the rings barely turn.

**Stage 6 — evening modes: done (2026-12-23).**
- **Chill** (rose): after work. No missions on the HUD and no mission in progress; reminders still come. The rings turn slowly.
  - The **Chill** protocol switches to it and says how the day went ("1 of 4 missions done today…"), instantly, without a Claude call.
- **Mix** (cyan Core, rose rings): work and evening together. The HUD keeps the top three missions and the reminders.
- The assistant's `set_mode` tool knows both modes.
- Tested end to end on test data: Shutdown (closed the test work app, then Off duty), Chill, Mix.

**Stage 7 — apps per mode: done (2026-12-23).**
- **Evening apps** (Config; Steam and Discord before the user picks): Chill and Mix open them.
- **Chill** closes the work apps, opens the evening apps, then chill mode and the wrap-up.
- **Mix** opens the evening apps and keeps the work apps.
- **Always open** (Config; Telegram before the user picks): opened with the work and the evening apps, never closed by Finish work or Chill.
- The Chill and Mix chips run their protocols.
- **Shutdown** asks first (no answer is no), closes every open program the way their close buttons do (unsaved work can still ask), goes Off and turns the PC off in 60 seconds; "stop" cancels the countdown.
  - `SIDEKICK_DRY_SHUTDOWN` makes it a test run that closes nothing and keeps the PC on.
- Tested on test data: Chill closed the test work app, kept Telegram, and found Steam and Discord already open. A Shutdown left without an answer stopped at "Ask first" and closed nothing.

**Stage 8 — a desktop application: done (2026-12-23).** The Command Deck is an ordinary window, not an overlay:
- title bar, taskbar, Alt+Tab, minimise/maximise, resizable (at least 1000×640);
- it opens at launch where it was left (maximised or its size and place: `win.deck`, `win.deck.max`); maximised the first time;
- ✕ and the Hide button hide it to the tray, where Sidekick goes on listening and reminding; Quit is in the tray menu;
- the hotkey brings it to the front, or hides it when it is in front. Esc closes forms and goes back to home, never hides;
- shown again, it keeps the view that was open;
- the HUD hides while the window has focus (it would cover it).

**Stage 9 — Jira and mail: done (2026-12-23).** `src/inbox.rs`, checked every 5 minutes (and "Check now"):
- **Jira Cloud** (REST API, email + API token): the open issues assigned to the user, in the deck's new Inbox module; "+ Mission" adds one to today.
- **Gmail** (IMAP, app password) and **Outlook** (IMAP with XOAUTH2: a device-code sign-in through an app the user registers in Azure). Unread mail of the last 3 days, read only (EXAMINE: nothing is marked read).
- **Suggested tasks:** Claude reads new mail and picks what asks the user to do something, with a title, details and the project. They show in the HUD (a "From mail" pod), on the deck's home (an Inbox panel with Add / Dismiss) and in Inbox, with a chime in work, mix and chill. The assistant can list, add and dismiss them, and list and add Jira issues.
- Secrets (Jira token, Gmail app password, Outlook sign-in) live in Windows Credential Manager. Mail is kept in the `mail` table for a month.
- The HUD empties itself while the deck window is in front.
- Fixed a refresh loop between the deck and the other windows.
- Tested on test data: the classification (a task with its project; a digest is not a task), the automatic check, Add and Dismiss, the HUD pod, Config. Real Jira, Gmail and Outlook accounts are not tested yet.

**Stage 10 — Calendar module: done (2026-12-23).** The deck's new Calendar module shows a week (‹ › to move) of every calendar from its private iCal link (Google Calendar: Settings → the calendar → Integrate calendar → secret address). Each event shows its time, place and calendar, with "Join" for its Google Meet / Zoom / Teams call (from the event's conference field, place or description), "Prepare" (the assistant briefs on what relates to it) and "+ Mission" (adds it to that day). The home Timeline opens it. Read only: nothing is changed in the calendar.

**Stage 11 — Limits panel: done (2026-12-23).** `src/limits.rs`. On the deck's home:
- **Claude Code plan:** the 5-hour and weekly limits (used % and reset time). Claude Code gives them only to its status line (`rate_limits` in the status line's input), so "Connect" makes `sidekick.exe --statusline` that command: it saves the limits to `claude_limits.json` in the data folder and prints the user's previous status line (run as it was) or "5h N% · week N%". Claude Code's settings are backed up first; "Disconnect" (Config → Limits) puts the old line back. Pro, Max and Ultra plans only; the numbers update while Claude Code is in use.
- **Claude API:** requests and input/output tokens left a minute, from the `anthropic-ratelimit-*` headers of Sidekick's own requests, and Sidekick's requests and tokens today.

**Stage 12 — Air raid alerts, Poltava district: done (2026-12-23).** `src/alerts.rs`, every 30 seconds, from siren.pp.ua/api/v3/alerts (public, no token). Only Полтавський район counts (or the whole oblast when it is alerted as one), and only the red level (the siren); yellow is listed, not announced. The deck's right column starts with an "Air raid" panel (red and pulsing during an alert: since when, how long, the threat, today's count and total time); the HUD shows a red pod first, in every mode. When an alert starts or ends Sidekick chimes and says so (not in the Off mode). Today's alerts are kept in `air_alerts.json`.

**Stage 13 — A small HUD: done (2026-12-23).** At the user's request the HUD's status is one small block: the Jarvis core (the deck's animated core, small, in the mode's colour, reacting to listening and questions), the mode, and an air raid icon for Poltava district (green: no alert, yellow: a lesser danger, red and blinking: the siren, grey: not read yet). No missions, no clock, no event line, no alert pod. The assistant, protocol, reminder and mail-suggestion pods still appear only while they matter.

**Stage 14 — HUD mail and a better alert icon: done (2026-12-23).** The HUD no longer shows the tasks suggested from mail. Instead its block shows an envelope with the number of unread messages in the inboxes (Gmail + Outlook, counted at each check with IMAP `UNSEEN`), and for a minute after new mail comes in a "New mail" pod lists up to three (subject and sender), with a chime in work, mix and chill. The air raid icon is a shield: green with a tick, yellow with "!", red with a missile and a pulsing ring, grey while not read yet.

**Stage 15 — The HUD shows only icons: done (2026-12-23).** No text pods any more (no replies, protocol steps, reminders or mail on the HUD). The one block holds the Jarvis core, the mode, the air raid shield, and an icon for each thing waiting in Sidekick, only while it waits: a question for yes/no (amber, blinking), a reply just given (for 25 s), unread mail (with the count), tasks from mail to check (with the count), reminders due within the hour. Off duty keeps only the question and the reply. The details are on the deck.

**Stage 16 — One hold key, tabbed settings, a steady HUD: done (2026-12-23).**
- The meeting pause key is gone: the voice key, held, pauses the call and translates in a meeting (the Meeting mode, or subtitles running) and is a voice command otherwise. The release ends what the press started.
- Settings open from a gear by the clock (no Config module in the bar) and are split into tabs: General (hotkeys, voice, Claude, HUD), Work (automation, projects, folders), Apps, Connections (calendar, Jira and mail, limits, claude.ai chats), Meetings.
- The HUD is replaced only when what it shows changes (it blinked whenever any window reloaded), its core runs the deck's animation at half speed and carries its motion across redraws, and the alert icons pulse more slowly.

**Stage 17 — Folding panels, a Core with states and depth, mode colours everywhere, the core as the icon: done (2026-12-23).** Every side panel folds to its head and a one-line summary (the next mission, the next event, CPU/RAM/GPU, the 5-hour limit…) and opens on a click; what is folded is kept, and the status panels start folded. The side columns scroll when they still do not fit. The Core is built of layers at their own depths with two gyroscope orbits, sways slowly and tilts towards the pointer. Its states: standing by (slow), thinking (an arc sweeps, a deep slow pulse), working (fast rings, a ring of ticks that flashes at each step, the step as the caption), speaking (the centre pulses on each word: tts.rs finds where the words start in Piper's recording and sends them with the `speech` event), listening (follows the microphone). The mode's colour (`--mode`) now tints the whole deck and the HUD, not only the Core: panels, lines, buttons, text. The app's icon is the core (icons/make_icon.py), and the tray and taskbar icons take the mode's colour (src/icon.rs).

The redesign brief is complete. Not verified by ear or live: the cues, the scheduled briefing and shutdown, and the protocols Meeting prep, Debrief and Shutdown.

## Open design questions

1. **Deck size.** Should the Deck cover the whole screen, or float as a large centred panel over a blurred desktop?
2. **Missions on the Deck.** A list, or orbiting nodes around the Core?
3. ~~Where the HUD pods dock.~~ Settled: a chosen corner and monitor (Config).
4. ~~The Core's form.~~ Rings, with an orb and waveform that follow the microphone.
