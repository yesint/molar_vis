"""Render a 360-degree rotation of 2LAO with a matching label for each protein residue."""

import json
from pathlib import Path

import molar_vis as mv


ROOT = Path(__file__).resolve().parents[1]
PDB = ROOT / "tests" / "2lao.pdb"
OUTPUT = ROOT / "target" / "demos" / "2lao-residue-labels" / "2lao-residue-labels"


def make_session(viewer, path):
    viewer.add_mol(mv.System(str(PDB)), source_path=str(PDB))
    viewer.save_session(str(path))
    scene = json.loads(path.read_text())
    view = scene["view"]
    view["axes_on"] = False
    # The long principal axis of 2LAO stays vertical throughout the orbit.
    camera = view["camera"]
    camera.update(
        target=[3.21233965, 5.96748786, 2.67313127],
        orientation=[0.53223097, -0.43750792, -0.02768618, 0.72425858],
        distance=8.45906469, scene_radius=3.48382019, fov_y=0.7853982,
        fill=0.88, projection="Orthographic", gi=0.0,
    )
    camera["background"].update(kind="Solid", color=[0.028, 0.037, 0.052, 1.0])
    camera["depth_cue"].update(enabled=True, mode="Linear", start=0.18, strength=0.65)
    camera["ao"]["enabled"] = camera["shadow"]["enabled"] = False

    molecule = scene["molecules"][0]
    molecule["show_box"] = False
    protein = molecule["reps"][0]
    protein.update(
        sel_text="protein", kind="BallAndStick", color="ResId",
        params={"BallAndStick": {"sphere_scale": 0.23, "bond_radius": 0.014,
                                 "bond_smoothing": 0.0, "bond_color_blend": 0.0}},
    )
    # The whole-protein representation supplies the bonds between adjacent residues.
    molecule["reps"] = [protein]
    palette = view["colors"]["categorical"]
    residues = sorted({(int(line[22:26]), line[17:20].strip())
                       for line in PDB.read_text().splitlines()
                       if line.startswith("ATOM  ") and line[21] == "A"})
    for number, name in residues:
        molecule["reps"].append({
            **protein,
            "sel_text": f"(chain A) and (resid {number})",
            "label": {
                "text": f"{name.title()}{number}", "font_size": 18.0,
                "color": palette[number % len(palette)][:3],
                "position": {"Automatic": {"gap": 4.0}},
            },
        })
    path.write_text(json.dumps(scene, indent=2) + "\n")
    viewer.load_session(str(path))


def main():
    OUTPUT.parent.mkdir(parents=True, exist_ok=True)
    viewer = mv.spawn_headless()
    make_session(viewer, OUTPUT.with_suffix(".mvs"))
    viewer.render(str(OUTPUT.with_suffix(".png")), width=1536, height=1536)
    movie = viewer.movie()
    movie.rotate(360, duration=12, easing="linear")
    movie.render(str(OUTPUT.with_suffix(".mp4")), width=1536, height=1536,
                 fps=24, crf=16, background=True).wait()


if __name__ == "__main__":
    main()
