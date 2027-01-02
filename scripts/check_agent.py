"""Exercise both directions of the desktop agent channel with a real GPU window."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time


def check(viewer, directory):
    def send(op, **fields):
        if "--verbose" in sys.argv:
            print(op, fields, flush=True)
        print(json.dumps(dict(op=op, **fields)), file=viewer.stdin, flush=True)
        return json.loads(viewer.stdout.readline())

    def call(op, **fields):
        reply = send(op, **fields)
        assert reply["ok"], reply
        return reply["result"]

    assert not send("unknown")["ok"]
    for _ in range(100):
        state = call("state")
        if not state["loading"] and state["molecules"]:
            break
        time.sleep(0.1)
    m = state["molecules"][0]
    mol = m["id"]
    controls = call("controls")
    catalog = {entry["example"]["op"] for entry in call("describe")}
    assert all(c["binding"] in catalog for c in controls if c["binding"])
    gaps = call("controls", gaps_only=True)
    if "--audit" in sys.argv:
        for c in controls:
            print(c["role"], c["label"], c["binding"], c["value"], c["gaps"])
    assert not gaps, json.dumps(gaps, indent=2)
    print(f'{len(controls)} startup controls passed the metadata audit.', flush=True)

    def widget(label):
        matches = [c for c in call("controls") if c["label"] == label]
        assert len(matches) == 1, (label, matches)
        return matches[0]

    def click(label):
        call("control", id=widget(label)["id"], action="click")

    # Menu state must follow the actual popup, including Escape dismissal.
    call("input", events=["leave"])
    for label in ["Molecule", "Session", "Render", "Edit", "Analysis", "Help",
                  "Molecule menu", "Representation menu"]:
        click(label)
        assert widget(label)["value"] is True, label
        call("input", events=[{"key": "Escape"}, {"release": "Escape"}])
        call("state")
        assert widget(label)["value"] is False, label

    click("Collapse side panel")
    assert not call("state")["panel"]
    call("panel", visible=True)
    assert widget("Collapse side panel")["value"] == "visible"
    click("Representations")
    assert not call("state")["molecules"][0]["expanded"]
    call("expand", mol=mol, open=True)
    click("Representation settings")
    assert call("state")["molecules"][0]["reps"][0]["expanded"]
    call("expand", mol=mol, rep=m["reps"][0]["id"], open=False)
    assert widget("Representation settings")["value"] == "closed"
    # Verify both the UI and the scene after edits, using the original stable ID.
    target = dict(mol=mol, rep=m["reps"][0]["id"])
    for badge, fields in [("m0", {"mol": mol}), ("r0", target)]:
        click(badge)
        molecule = call("state")["molecules"][0]
        row = molecule if badge == "m0" else molecule["reps"][0]
        assert not row["visible"], badge
        call("show", **fields, visible=True)
        assert widget(badge)["value"] == "visible"
    for op, value in [("color", "Chain"), ("material", "Glossy"), ("style", "VDW")]:
        call(op, **target, name=value)
        assert widget(op.title())["value"] == value
    call("select", **target, text="name CA")
    assert widget("Selection")["value"] == "name CA"
    assert call("atoms", **target)["total"] < m["atoms"]
    call("select", **target, text="all")
    click("Add representation")
    added = call("state")["molecules"][0]["reps"]
    assert len(added) == len(m["reps"]) + 1
    call("delete_rep", mol=mol, rep=added[-1]["id"])
    controls = call("controls")
    centre = next(c for c in controls if c["binding"] == "center_pick")
    assert not centre["gaps"], centre
    call("control", id=centre["id"], action="click")
    assert call("state")["center_pick"] != state["center_pick"]
    call("center_pick", on=False)
    assert not send("control", id="stale", action="click")["ok"]
    assert "view" in call("settings")
    # Exercise GPU hover and click selection through the real viewport.
    viewport = next(c for c in controls if c["label"] == "Molecular viewport")
    left, top, right, bottom = viewport["rect"]
    call("pick", mode="Click", scope="Atoms")
    popup = next(c for c in controls if c["binding"] == "view_popup")
    call("control", id=popup["id"], action="click")
    assert call("state")["view_popup"]
    assert len(call("controls")) > len(controls)
    call("view_popup", on=False)
    assert not call("state")["view_popup"]
    call("input", events=[{"move": [(left + right) / 2, (top + bottom) / 2]}])
    hit = None
    for _ in range(50):
        current = call("state")["hover"]
        if current is not None and current == hit:
            break
        hit = current
        time.sleep(0.02)
    assert hit is not None
    call("input", events=[{"down": "left"}, {"up": "left"}])
    picked = call("atoms", mol=mol)["atoms"]
    assert picked == [hit["atom"]], (picked, hit)
    call("clear_selection")
    assert call("atoms", mol=mol)["total"] == 0
    call("highlight", mol=mol, text="index 0:2")
    assert not send("highlight", mol=mol, text="(")["ok"]
    assert call("state")["molecules"][0]["selection"]["count"] == 3
    assert [a["index"] for a in call("atoms", mol=mol)["atoms"]] == [0, 1, 2]
    call("accept", mol=mol)
    rep = call("state")["molecules"][0]["reps"][-1]["id"]
    assert call("atoms", mol=mol, rep=rep)["total"] == 3
    call("view", step={"action": {"kind": "move", "yaw": 20}, "duration": 0})
    pose = call("state")["pose"]
    assert pose != state["pose"]
    path = str(directory / "window.png")
    shot = call("screenshot", path=path)
    assert Path(path).read_bytes().startswith(b"\x89PNG")
    for i in range(3):
        other = directory / f"capture-{i}.png"
        assert call("screenshot", path=str(other))["size"] == shot["size"]
        assert other.is_file()
    assert not send("screenshot", path=path)["ok"]
    print(shot, flush=True)
    w, h = [n / shot["pixels_per_point"] for n in shot["size"]]
    call("pick", mode="Off", scope="Atoms")
    call("input", events=[{"move": [w * .7, h * .5]}])
    call("input", events=[{"down": "left"}])
    call("input", events=[{"move": [w * .75, h * .52]}])
    call("input", events=[{"move": [w * .8, h * .53]}])
    call("input", events=[{"up": "left"}])
    assert call("state")["pose"] != pose
    call("delete_rep", mol=mol, rep=rep)
    assert not send("atoms", mol=mol, rep=rep)["ok"]
    call("undo")
    assert call("atoms", mol=mol, rep=rep)["total"] == 3
    call("redo")
    assert not send("atoms", mol=mol, rep=rep)["ok"]
    call("trajectory", mol=mol, path="tests/2lao_traj.pdb", to=2, stride=2)
    for _ in range(100):
        loaded = call("state")
        if not loaded["loading"]:
            break
        time.sleep(0.05)
    assert loaded["molecules"][0]["frames"] == 3, loaded["status"]
    call("frame", mol=mol, index=2)
    assert call("state")["molecules"][0]["frame"] == 2
    session = directory / "scene.mvs"
    call("save_session", path=str(session))
    assert session.is_file()
    call("close")
    assert viewer.wait(timeout=10) == 0
    print("Agent checks passed.")


if __name__ == "__main__":
    binary = Path(sys.argv[1]).resolve()
    with tempfile.TemporaryDirectory(dir=binary.parent) as tmp:
        with subprocess.Popen([binary, "--agent", "tests/2lao.pdb"],
                              env=dict(os.environ, MOLAR_VIS_DEBUG_DEFAULTS="1"),
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              text=True) as process:
            try:
                check(process, Path(tmp))
            finally:
                process.terminate()
