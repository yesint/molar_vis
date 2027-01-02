# Shared desktop control

Launch the ordinary desktop viewer with `--agent` first. The user can keep
working in the window while the launching process reads its state and sends
commands. The title includes `[agent]`. Only the launching process needs the
pipes. The viewer opens no network listener and provides no way to attach to
another window.

```sh
cargo run -p molar_vis -- --agent tests/2lao.pdb
```

All regular launch arguments work, including a session path or a structure
and trajectory. Keep the process running and its stdin open. In a terminal,
enter one JSON object per line. A client should flush each request and read
one line from stdout. Diagnostics go to stderr. Example requests follow.

```jsonl
{"op":"describe"}
{"op":"state"}
{"op":"controls","gaps_only":true}
```

Replies have the form `{"ok":true,"result":...}` or
`{"ok":false,"error":"..."}`. Commands run in order. A successful input
reply acknowledges delivery. Read back the state to verify the effect.
Closing stdin detaches the client and leaves the window interactive.
The `close` command exits the viewer and can discard unsaved work.

## Observe the shared scene

The following example polls the same window for ten seconds. It prints the
camera pose, active selections and selected rows when they change. For a
longer session, retain the process and keep using the same pipes.

```python
import json
import subprocess
import time

viewer = subprocess.Popen(
    ["cargo", "run", "-p", "molar_vis", "--", "--agent", "tests/2lao.pdb"],
    stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
)

def call(op, **fields):
    print(json.dumps(dict(op=op, **fields)), file=viewer.stdin, flush=True)
    line = viewer.stdout.readline()
    if not line:
        raise EOFError("Viewer closed")
    reply = json.loads(line)
    if not reply["ok"]:
        raise RuntimeError(reply["error"])
    return reply["result"]

previous = None
for _ in range(50):
    state = call("state")
    rows = [(m["id"], m["selected_rep"], m["selection"], m["frame"])
            for m in state["molecules"]]
    current = state["pose"], state["selected_mol"], rows
    if current != previous:
        print(current)
        previous = current
    time.sleep(0.2)
```

Read `state` again after the user edits the scene. The viewer reports
snapshots on request. Changes between samples can be missed. Molecule,
group and representation IDs identify live objects. Refresh IDs after
loading a session or replaying edits. Frame, group member and atom indices
start at zero. Atom coordinates and camera distances use nanometres.

- `selected_mol` and `selected_rep` identify sidebar rows. Each molecule's
  `selection` describes its active highlight, including a click or lasso.
  It is null when no atoms are highlighted.
- `atoms` reads the highlight. Supply `rep` to read that representation's
  evaluated atoms instead. The response includes the total and up to 512
  atoms starting at `offset`. The selection field's draft `text` can differ
  from its `committed` expression while a user edits it.
- `hover` reports the latest GPU pick when picking is active. Allow a few
  frames after moving the pointer. The camera, pose, pointer, trajectory
  frames and undo and redo labels provide additional context.
- `load` adds a structure. `open_session` replaces the scene.
  `trajectory` streams frames into a molecule. Its optional `from` and
  `to` bounds are inclusive. Check `loading`, `busy`, `status` and the
  resulting objects after asynchronous requests. For a settled picture,
  wait for `animating` and relevant representations' `building` flags to clear.
- `save_session` uses the normal session writer, including file replacement
  and edited molecule copies. Read the returned warnings. A screenshot
  requires a new path and captures the viewer and its panels as a PNG.
  It excludes other windows and operating system dialogs.

The `panel` command sets sidebar visibility. The `expand` command accepts a
molecule ID and an optional representation ID. It controls the corresponding
row and reports its state through `expanded`.

```jsonl
{"op":"panel","visible":true}
{"op":"expand","mol":1,"rep":1,"open":true}
```

## Direct commands and UI input

Use `describe` for the [command examples and corresponding checks](../crates/molar_vis_core/src/app/agent/commands.json).
Replace example IDs with current IDs. These requests highlight Cα atoms,
focus on them and enable residue picking.

```jsonl
{"op":"highlight","mol":1,"text":"name CA"}
{"op":"view","step":{"action":{"kind":"focus","mol":1,"selection":"name CA"},"duration":0.3}}
{"op":"pick","mode":"Click","scope":"Residues"}
```

Highlight combinations are `replace` (default, across the scene), `add`
and `subtract`. Use `accept` to create a representation or `clear_selection`
to discard highlights. Pick modes are `Off`, `Info`, `Click` and `Lasso`.
Scopes are `Atoms`, `Residues` and `BoundH` (lasso only). The `view`
command accepts a [ViewStep](../crates/molar_vis_core/src/animation.rs).
Use degrees for rotation and seconds for duration. To restore a pose, set
the action kind to `to` and its `view` field to the previous `state.pose`.

Use `controls` to inspect the last egui frame. Each entry has a temporary
ID, role, label, rectangle, enabled and focus flags, advertised actions
and available values. Request the list again after layout changes.
Use the current ID with `control` and an advertised action such as
`click`, `focus`, `increment`, `decrement` or `set` with a numeric `value`.
Verify changes on the next frame. A widget may ignore an action.

For custom gestures and text input, use `input`. Coordinates are logical
points from the upper left. Divide screenshot pixels by `pixels_per_point`.
Find the viewport rectangle by its label `Molecular viewport`. Send drag
steps in separate requests. Pair each press with a release.

```jsonl
{"op":"input","events":[{"move":[620,280]},{"down":"left"}]}
{"op":"input","events":[{"move":[680,320]}]}
{"op":"input","events":[{"up":"left"}]}
{"op":"input","events":[{"wheel":[0,60]}]}
{"op":"input","ctrl":true,"events":[{"key":"A"},{"release":"A"}]}
{"op":"input","events":[{"text":"name CA"},{"key":"Enter"},{"release":"Enter"}]}
```

The last two requests assume a focused text field. Other buttons are
`middle` and `right`. Use `"leave"` for a pointer exit and `shift`, `ctrl`
or `alt` for modifiers. Input shares the user's pointer and keyboard focus
inside egui. Coordinate gestures with the user. Native file dialogs require
desktop interaction. Prefer commands that accept paths.

## Automated checks

The normal native core test suite includes
[`app::agent::audit`](../crates/molar_vis_core/src/app/agent/audit.rs).
It renders egui without a GPU, visits each representation style and tab,
and checks the settings pages, including style and material defaults.
For each enabled slider, spin box, checkbox and inactive tab, it sends a
control action, redraws the page and compares the reported value with the
requested value. Each probe starts with a fresh model. Controls of these
types added to an existing test page are discovered automatically.

The [desktop test](../scripts/check_agent.py) checks the initial window
with built-in defaults. It fails on missing control metadata, unknown
bindings and failed interactions. It opens each menu, checks its state
and dismisses it. It also checks the sidebar, expansion, visibility,
representation changes, picking, dragging, screenshots and history.

The two tests have different coverage. A successful widget test verifies
the egui action and readback. A separate scene command may still be useful.
The tests cannot discover custom drawings without an accessibility node,
controls in unopened dialogs or options hidden by the initial settings.
Add a test scenario when adding a page or a conditional control.

## Find and fix scripting gaps

1. Open the relevant panel or menu and inspect `controls` with
   `gaps_only` set to true. Compare it with a screenshot to find custom
   drawings without a widget node. Repeat this for different styles and
   selection modes. A single frame covers only widgets built in that frame.
2. Review the flags. A missing `binding` means the widget has no recorded
   command. A binding of `control` uses widget actions and `input` uses
   gestures. A missing `action` indicates that the control lacks a suitable
   action, such as `set` for a slider. The `value` flag applies to stateful
   controls. Check the effect of a momentary button in the scene. The
   `label` flag includes icon-only controls. Plain selectable text is excluded.
3. Reuse the UI's operation in `app/agent.rs`. Add a readback field to
   `state` or use `settings` or `atoms`. Add a request and its check to
   `app/agent/commands.json`. Use `widgets::control_info` to label custom
   controls and link them to the command. Keep dynamic widget IDs out of
   scripts that can use stable scene IDs.
4. Test both directions. Drive the UI and read the state, then send the
   direct command and check the widget. Add a regression to the existing
   Rust tests or the desktop check.

```sh
cargo test -p molar_vis_core --lib app::agent -- --nocapture
cargo build -p molar_vis
python3 scripts/check_agent.py ~/.cargo-target/debug/molar_vis --audit
```

The desktop check opens and closes its own test window. Leave its pointer
undisturbed during the simulated gestures. The audit prints each startup control, its binding,
its current value and any gaps. Use `--verbose` to trace requests.
