# Prototype: two-column tile layout

Branch: `prototype/tile-layout` (based on main at 45c2eb1, SPEC revision 115).
This is a layout prototype for evaluation on the real machine. It changes
only how the main window arranges its existing blocks; every control,
label, and behavior is the same as on main.

## Same-process background mode (branch `prototype/same-process`)

This branch forks the tile-layout prototype and replaces the
two-process GUI/headless runtime with one process. There is no
headless process anymore and nothing is handed over:

- The app state (config, launcher, relay, watcher, automation,
  log buffer) lives outside the eframe window. main() owns it
  and runs a phase loop: a window phase, then a background
  phase, alternating in the same process. Each window is a
  fresh `GuiSession` borrowing the state, so closing the window
  into background mode destroys the window and the process —
  and its PID — keeps running the runtime; the tray's Show
  recreates the window in the same process.
- While windowless, a loop in the app runs the same work the
  window's logic() runs: the watcher snapshot, process exit
  polling on the 250 ms cadence, the trigger and condition
  automation frame (delayed actions included), the relay
  no-packet hint, and the config save flush. Its decisions go
  through `exit_lifecycle::decide_background_flow`: a Setup
  exit request (the named event, or the tray Exit) wins over a
  simultaneous show request; a show request (the tray Show, or
  a second launch asking for the window) recreates the window;
  otherwise the loop continues.
- The close decision is unchanged: tray hide when a delayed
  automation is pending (the window must stay for the pending
  action's repaint), background mode otherwise, full exit when
  minimize-to-tray is off or an exit is latched. Only the
  background destination changed.
- `--headless` starts the background phase directly in this
  process (the login autostart effect is unchanged); a second
  launch then asks this process for its window through the
  open-GUI request event, which the background loop polls.
- Start-on-login is a per-user scheduled logon task, ported
  from main (which replaced the Run key with it): the app
  generates the task XML for the current user's SID — a logon
  trigger with no delay, least privilege, the `--headless`
  argument when the background-mode login setting is on — and
  registers it with schtasks when the setting is toggled, and
  reconciles it when the app state is constructed, so a
  `--headless` background start reconciles too. Registering
  clears any Run value an older version left, so the two
  mechanisms never coexist. The uninstallers delete the task
  only when its action points at their install's exe.
- The first-run tray notice fires from this process's tray on
  background entry; its fresh-config rule and once-only
  persistence are unchanged.
- Removed: the handoff payload and its `--wait-for-parent` /
  `--handoff-state` arguments, the cross-process spawn and wait
  helpers, `Launcher::running_processes` with the job-name
  reopening it fed, the separate headless runtime and its tray
  flavor, and the ctrlc dependency. `src/handoff.rs` and
  `src/headless.rs` remain as comment-only tombstones because
  the push route cannot delete files; lib.rs no longer declares
  them. SPEC.md is untouched on this branch too.

What resets when the window is recreated: only egui-memory
state (scroll offsets, collapsing headers). The side column
width, the log panel, drafts and every runtime state live in
the app state and carry across. The watcher and the relay
controller rebind to each new window's context.

Background memory: entering a background phase drops every
retained clone of the dead window's egui context — the
logger's, the relay controller's and worker's (now one shared
slot, so the clear reaches the worker), the watcher's, the
installer exit watcher's (also a shared slot now), the
fallback discovery's, and the tray's (released by a posted
message; its Win32 wake is authoritative, as before) — so the
context, its font atlas and texture registry are freed with
the window. The process then compacts its heap and empties
its working set, handing the window phase's freed pages back
to the OS instead of sitting on the peak. The log records the
memory counters (private WS, working set, private bytes) at
the close — labelled by the path taken, tray hide or
background — and again 5 seconds after a background phase
starts, after a second release, so the settled footprint is
readable in the log panel. Note the working-set emptying
lowers the resident figures, not the commit charge (the heap
compact is what lowers that), and pages handed back cost
faults if a recreated window touches them again.

Real-machine checks for this branch: close the window with
background mode on and confirm the process stays (same PID in
Task Manager) with the relay and automation live; a delayed
trigger and a condition rule fire while windowless; tray Show
recreates the window with the log and drafts intact; tray Exit
and the installer exit request quit the process with and
without a window; a `--headless` login start shows the tray
only, and launching the exe again opens its window.

## The arrangement

The main window is two columns, unconditionally:

- Left column: a resizable side panel holding four cards in group
  frames, top to bottom. Dragging the panel's right edge resizes it,
  from 100 px up to everything the window leaves after the apps
  list's 100 px minimum and a 40 px slack; the width is kept for
  the session, not saved to the config. It starts at the even
  split: half of the width inside the central panel's frame,
  which puts the divider at the window's center (632 px of
  cards column at the 1280 px starting window). An earlier fixed
  380 px start left the cards narrow enough that parts of a
  card (the launcher path row's Browse button, for one) were
  cut off at first launch.
  1. VRChat — the status line, the launch buttons, the per-instance
     rows, the launcher path, and the custom launch options. Its own
     strong "VRChat" row is the card's heading.
  2. Relay — headed "Relay": the listen port, the start/stop button
     and state, the packet counters, the HMD / SteamVR / VRChat
     states, and the port-conflict banner when one is showing.
  3. Launch presets — the preset list and the selected preset's
     editor. Its own strong title row is the card's heading.
     (Per-app automation settings stay in the app rows, in the right
     column, as before.)
  4. Settings — headed "Settings": the relay auto-start toggle, the
     UI language, the Advanced block, the exit / login / tray
     toggles, the config file path, and the version row with the
     update check, its auto-check toggle, the update banner, and
     the Quit button.

- Right column (the rest of the width): the apps list — the title
  row with Add App / Undo delete, the folder creation row, the
  selection buttons, and the folder sections with their app rows,
  including drag reorder and the drag tile.

Both columns share the same inner margin on their left and right
(8 px): the card column takes it from its panel frame and the
apps list from a frame around its scroll area. The list used to
have no margin, so its heading and buttons sat against the
divider while the cards had the panel frame's padding; the slack
in the side column's clamp grew from 24 px to 40 px to cover the
list's margins, so the list's drawn width keeps its minimum.

The log panel at the bottom is unchanged.

## The contents are verticalized

The blocks were written for the full window width: their elements
sat in a few long lines. In narrow columns that made the columns
wide in effect even when they were narrow on screen, so the
contents were rearranged into short stacked lines instead — same
controls, same handlers, same state; only the arrangement changed.

- App rows: the name line (checkbox, name field, status, Start or
  Stop, Remove, grip), then the switches line (Use OSC, Relay, Test
  packet), then one line each for Host, Port, File, Args, and
  Working folder, then the order line. The Automation section
  stacks each trigger source as a small group of short lines, and
  the folder selector has its own line at the end.
- VRChat card: the status on its own line, Launch and Stop on the
  next, the default-preset Launch button on a line of its own; each
  tracked instance takes two lines (name and state, then its port
  pair and origin with its Stop and Show window buttons). The
  launcher path field takes the width the card leaves it instead of
  demanding a fixed 430 px, and the launch-option fields cap at
  430 px but never demand it.
- Relay card: the port line, then a counters line (received,
  forwarded, dropped, blocked), then one line per watched state.
- Launch presets: each preset takes a name line and two button
  lines; the editor's fields stack one per line.
- Settings card: one toggle per line; the config path gets its own
  line.
- The apps header stacks too: the selection buttons form a 2×2
  group, and a folder row puts its name and count on one line and
  its Start all / Stop all buttons on the next.

Measured natural widths (headless harness, DejaVu Sans, content
width each block reports inside a 120 px scroll viewport; the app
row is its settled stored natural width):

| Block | Before | After |
| --- | --- | --- |
| App row | ~773 px | 406 px |
| VRChat card | 582 px | 218 px |
| Relay card | 846 px | 270 px |
| Launch presets card | 605 px | 337 px |
| Settings card | 536 px | 319 px |

At the starting widths — the cards column at the even split,
632 px at the default window size — every card fits without
horizontal scrolling, and an app row needs only a small
sideways scroll at most. The per-column horizontal bars are
the safety net for anything wider, and each appears only
when the content actually overflows its column.

## No stacked fallback

Earlier rounds kept the old single-column layout as a fallback
below a width threshold, with a decision function choosing between
the two layouts. The window's minimum width is 960 px, far above
where the two columns engage, so the fallback never appeared in
practice; the owner asked for it to go. The two-column layout is
now unconditional and the decision machinery is deleted. What
remains is the side column's width clamp, derived from the window
width so the apps list always keeps its 100 px minimum: the side
column may take everything but the 40 px slack and that minimum.

Both minimums started out protective (the list kept 600 px, the
side column 320 px). The owner asked for the opposite — both sides
narrowable to extremely thin, so nearly the whole window can go to
either column — and both minimums are 100 px. An earlier round also
capped the side column at a fixed 900 px; on the owner's window
that cap, not the minimums, was what stopped the divider, so the
cap is derived from the window width now, as described above.

## The app row's natural width

The name and file lines anchor their fixed controls to the right
edge with right-to-left layouts. In a column narrower than the
row's natural width the placer keeps marching left past the
content's left edge (verified headlessly with the real row code:
at a 200 px column the name line's left part sat at −87 px
relative to the content origin, the file line's at −135 px),
every following element is laid out from that spilled edge, and
since a scroll area positions its content at the origin minus the
offset, the spilled part sits left of the viewport at every
offset: unreachable. So each row is laid out in a strip as wide as
the wider of the available width and its natural width, measured
by the row itself on the previous frame, and the row always
starts at the content's left edge.

The measurement is per line. Plain left-to-right lines contribute
their content width directly. The two right-to-left lines do not
report their full width once they are squeezed (the flexible
field shrinks instead of spilling, and the line's reported extent
leaves the field's minimum out), so those two lines are summed
from their parts instead: each fixed control's own width, the
field at its minimum (name 120 px, file 140 px), and the gaps
between the parts. Block elements that are not lines of their own
— the Automation header — are covered by comparing the frame's
whole content against the lines at the end. The row's natural
width is the widest contribution plus the frame's margins, and it
is the same at every column width (406 px in the harness above,
at columns from 100 px to 900 px alike).

A regression test renders the real row in the apps column's scroll
configuration and checks all of this at five widths. The test
loads a real font into its context first: the app builds eframe
without bundled fonts, so a default test context has no font and
every text measures about zero width, which would exercise
nothing. With a font loaded, the test also asserts the settled
stored natural width against the frame width of a fresh entry at
the narrowest column — an independent derivation, since a fresh
entry's fields sit at their minimums by construction.

## Scrolling inside the columns

Each column scrolls in both directions. A scroll bar shows only
when the content overflows in its direction — the horizontal bar
sits at the bottom of a column only while something is wider than
that column, and a column whose content fits shows no bar at all.
Content wider than its column is reached by scrolling that
column sideways; after the verticalization above, that is the
exception rather than the rule.

## What to look at

- The swapped sides: cards on the left, the apps list on the
  right. Whether the list still feels like the main area.
- The starting split: at first launch the window starts split
  evenly, divider at the center. Check that no card needs
  sideways scrolling in that state (the launcher path row's
  Browse button included), and that an app row is usable in
  the width the list gets at the default window size.
- The divider: drag it across its whole range, down to 100 px on
  either side, and check that a squeezed column's content is
  reachable with its horizontal bar.
- App rows in a squeezed apps column: with real apps registered,
  narrow the right column (even to 100 px) and check that every
  part of a row — the name field and Use OSC checkbox at the left
  end included — is reachable with the column's horizontal bar,
  and that the rows below (order buttons, Automation header,
  folder selector) start at the same left edge.
- The settings card is long; check whether its scroll feels
  separate enough from the list's scroll.
- Drag reorder in the right column, including dropping onto folder
  sections, and the automation draft / Apply flow inside a row.

## Implementation notes

No behavior changed. The drawing blocks were split at their
existing seams (relay block / settings block / update block /
conflict banner in top_panel.rs; VRChat controls / launch presets
in vrchat_panel.rs) and are drawn by the two columns. Two i18n keys
were added for the card headings that had none: `card.relay` and
`card.settings`. SPEC.md is untouched on this branch; if the
prototype is adopted, the layout lands in the spec then.
