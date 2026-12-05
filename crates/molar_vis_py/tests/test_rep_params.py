"""Run with MOLAR_VIS_TEST_GPU=1 and the Python extension on PYTHONPATH."""
import json
import os
from pathlib import Path
import tempfile
import unittest


@unittest.skipUnless(os.environ.get("MOLAR_VIS_TEST_GPU") == "1", "requires a viewer display")
class RepresentationParameters(unittest.TestCase):
    def test_headless_geometry_updates(self):
        import molar_vis as mv

        pdb = str(Path(__file__).resolve().parents[3] / "tests" / "2lao.pdb")
        viewer = mv.spawn(visible=False)
        system = mv.System(pdb)
        rep = viewer.add_mol(system, source_path=pdb).reps[0]
        rep.style = "cartoon"

        with tempfile.TemporaryDirectory() as directory:
            session = Path(directory) / "scene.mvs"
            image = Path(directory) / "scene.png"

            def params():
                viewer.save_session(str(session))
                return json.loads(session.read_text())["molecules"][0]["reps"][0]["params"]

            def render():
                viewer.render(str(image), width=320, height=240)
                return image.read_bytes()

            rep.set_params(coil_radius=0.02, cutouts=True)
            thin = render()
            rep.set_params(coil_radius=0.08)
            self.assertTrue(thin != render(), "changing coil_radius must change the rendered image")
            expected = params()["Cartoon"]
            self.assertAlmostEqual(expected["coil_radius"], 0.08)
            self.assertIs(expected["cutouts"], True)

            for invalid in (
                {"coil_radius": 0.04, "width": 3},
                {"coil_raduis": 0.04},
                {"ribbon_width": float("nan")},
                {"coil_radius": True},
                {"cutouts": 1},
            ):
                with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                    rep.set_params(**invalid)
            self.assertEqual(params()["Cartoon"], expected)

            rep.style = "licorice"
            rep.set_params(bond_radius=0.06, bond_color_blend=0.5)
            with self.assertRaisesRegex(ValueError, "coil_radius"):
                rep.set_params(coil_radius=0.05)
            self.assertAlmostEqual(params()["Licorice"]["bond_radius"], 0.06)

            rep.style = "vdw"
            rep.set_params(vdw_scale=1.5)
            self.assertAlmostEqual(params()["Vdw"]["scale"], 1.5)

            rep.style = "ballstick"
            rep.set_params(bond_radius=0.03, sphere_scale=0.4, bond_smoothing=0.8)
            self.assertAlmostEqual(params()["BallAndStick"]["bond_smoothing"], 0.8)

            rep.style = "lines"
            rep.set_params(width=3, bond_color_blend=0.5)
            self.assertEqual(params()["Lines"]["width"], 3)

            rep.style = "interactions"
            rep.set_params(width=4, glowing_path=True)
            self.assertEqual(params()["Interactions"]["settings"]["line_width"], 4)

            rep.style = "surface"
            rep.set_params(quality=0, smoothing=2)
            with self.assertRaisesRegex(ValueError, "quality"):
                rep.set_params(quality=1.5)
            self.assertEqual(params()["Surface"]["smoothing"], 2)


if __name__ == "__main__":
    unittest.main()
