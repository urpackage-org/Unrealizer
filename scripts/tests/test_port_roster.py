"""Unreal II voice specs and release records from synthetic pack files."""

import contextlib
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from scripts import port_roster as roster


class Unreal2RosterTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def test_voice_inheritance_and_gender(self):
        pvs = roster.pvs
        rec = {"Voice": '"Pack.U2Voice_Test"', "species": "Pack.SpeciesU2_Test", "Mesh": "Pack.Test"}
        (self.root / "U2SG_Test.uc").write_text("defaultproperties {}")
        for parent, gender_line, expected_base, expected_gender in [
            ("MercMaleVoice", "", "XGame.MercMaleVoice", "male"),
            ("MercFemaleVoice", "", "XGame.MercFemaleVoice", "female"),
            ("AlienMaleVoice", "", "XGame.AlienMaleVoice", "male"),
            ("Other.CustomVoice", "VoiceGender=VG_Female", "Other.CustomVoice", "female"),
        ]:
            with self.subTest(parent=parent), patch.object(pvs, "U2", self.root), \
                    patch.dict(pvs.PORTS), patch.dict(pvs.FX), patch.dict(pvs.RAGDOLLS), \
                    patch.object(pvs, "fx_spec", return_value=None):
                (self.root / "U2Voice_Test.uc").write_text(
                    f"// class Old extends Wrong;\nclass U2Voice_Test\nextends {parent};\n"
                    f"defaultproperties\n{{\n{gender_line}\n}}"
                )
                roster.register_u2("Test", {"pack": "Test", "ragdoll": None}, rec)
                spec = pvs.build("Test", self.root)
                self.assertEqual(spec["voice_base"], expected_base)
                self.assertEqual(spec["gender"], expected_gender)

    def test_explicit_voice_gender_beats_base_class(self):
        pvs = roster.pvs
        rec = {"Voice": '"Pack.U2Voice_Test"', "species": "Pack.SpeciesU2_Test", "Mesh": "Pack.Test"}
        (self.root / "U2SG_Test.uc").write_text("defaultproperties {}")
        for parent, gender_line, expected in [
            ("MercFemaleVoice", "VoiceGender=VG_Male", "male"),
            ("MercMaleVoice", "VoiceGender=VG_Female", "female"),
            ("MercFemaleVoice", "", "female"),
            ("MercMaleVoice", "", "male"),
            ("MercMaleVoice", "// VoiceGender=VG_Male\nVoiceGender=VG_Female", "female"),
            ("MercMaleVoice", "/* VoiceGender=VG_Male */\nVoiceGender=VG_Female", "female"),
        ]:
            with self.subTest(parent=parent, line=gender_line), patch.object(pvs, "U2", self.root), \
                    patch.dict(pvs.PORTS), patch.dict(pvs.FX), patch.dict(pvs.RAGDOLLS), \
                    patch.object(pvs, "fx_spec", return_value=None):
                (self.root / "U2Voice_Test.uc").write_text(
                    f"class U2Voice_Test\nextends {parent};\ndefaultproperties\n{{\n{gender_line}\n}}"
                )
                roster.register_u2("Test", {"pack": "Test", "ragdoll": None}, rec)
                self.assertEqual(pvs.build("Test", self.root)["gender"], expected)

    def test_release_replaces_defaults_and_preserves_zero(self):
        upl = self.root / "Test.upl"
        upl.write_text('Player=(DefaultName="Test",Race="Human",BotUse=3,Menu="")')
        rec = {"_line": 'Player=(DefaultName="Alien",Race="Skaarj",BotUse=0,Text="Scout, veteran")'}
        roster.release_record(upl, rec)
        self.assertEqual(upl.read_text(),
                         'Player=(DefaultName="Alien",Race="Skaarj",BotUse=0,Text="Scout, veteran",Menu="")')

    def test_release_inserts_missing_fields_and_keeps_inferred_race(self):
        upl = self.root / "Test.upl"
        upl.write_text('Player=(DefaultName="Test",Menu="")')
        roster.release_record(upl, {"_line": 'Player=(DefaultName="Test",Race="Skaarj")'})
        roster.release_record(upl, {"_line": 'Player=(DefaultName="Test")'})
        self.assertEqual(upl.read_text().count('Race="Skaarj"'), 1)
        self.assertEqual(upl.read_text().count("BotUse=3"), 1)


class MainStagingTests(unittest.TestCase):
    """Drive main() with a fake port command and synthetic folders only."""

    ENTRY = {"pack": "P", "source": "P.ka", "asset": None, "anims": None, "donor": None, "ragdoll": None}

    def run_main(self, argv, install=None, runner=None):
        calls = []

        def fake_run(cmd, **kw):
            calls.append(cmd)
            if install is not None:
                (install / "System").mkdir(parents=True, exist_ok=True)
                (install / "System/PortA.u").write_text("")
            return subprocess.CompletedProcess(cmd, 0, json.dumps({"package_name": "PortA"}), "")

        with patch.object(roster, "ROSTERS", {"t": {"PortA": dict(self.ENTRY)}}), \
                patch.object(roster, "pack_records", return_value={}), \
                patch.object(roster.subprocess, "run", side_effect=runner or fake_run), \
                patch.object(sys, "argv", ["port_roster.py", "t", "--no-voice", *argv]), \
                contextlib.redirect_stdout(io.StringIO()) as out:
            code = roster.main()
        return code, calls, out.getvalue()

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.out = self.root / "out"
        self.ref = self.root / "ref"
        self.ref.mkdir()

    def test_repeat_staged_golem_bake_removes_only_its_own_rules_class(self):
        classes = self.out / "PortA/U2AnimRuntime/Classes"
        classes.mkdir(parents=True)
        mine = classes / "U2AnimRules_PortAMesh.uc"
        other = classes / "U2AnimRules_OtherMesh.uc"
        mine.write_text("old")
        other.write_text("keep")
        ref_rules = self.ref / "U2AnimRuntime/Classes"
        ref_rules.mkdir(parents=True)
        (ref_rules / "U2AnimRules_PortAMesh.uc").write_text("reference")
        code, _, _ = self.run_main(["--out", str(self.out), "--ut2004", str(self.ref), "--golem-bake"])
        self.assertEqual(code, 0)
        self.assertFalse(mine.exists())
        self.assertTrue(other.exists())
        self.assertTrue((ref_rules / "U2AnimRules_PortAMesh.uc").exists())

    def test_compiled_golem_bake_clears_rules_class_in_install(self):
        rules = self.ref / "U2AnimRuntime/Classes/U2AnimRules_PortAMesh.uc"
        rules.parent.mkdir(parents=True)
        rules.write_text("old")
        self.run_main(["--out", str(self.out), "--ut2004", str(self.ref), "--golem-bake", "--compile"],
                      install=self.ref)
        self.assertFalse(rules.exists())

    def test_failed_bake_restores_rules(self):
        rules = self.ref / "U2AnimRuntime/Classes/U2AnimRules_PortAMesh.uc"
        rules.parent.mkdir(parents=True)
        rules.write_bytes(b"original\r\n")
        args = ["--out", str(self.out), "--ut2004", str(self.ref), "--golem-bake", "--compile"]
        for rc in (1, 0):  # A zero exit without the compiled package also fails.
            code, _, _ = self.run_main(args, runner=lambda *a, **kw: subprocess.CompletedProcess([], rc, "{}", ""))
            self.assertEqual(code, 1)
            self.assertEqual(rules.read_bytes(), b"original\r\n")
        with self.assertRaises(OSError):
            self.run_main(args, runner=OSError("missing converter"))
        self.assertEqual(rules.read_bytes(), b"original\r\n")

        def replace(*args, **kwargs):
            rules.write_text("new")
            return subprocess.CompletedProcess([], 1, "{}", "")

        self.run_main(args, runner=replace)
        self.assertEqual(rules.read_text(), "new")
        if sys.platform != "win32":
            rules.rename(rules.with_name("previous.uc"))
            rules.symlink_to("previous.uc")
            with self.assertRaises(OSError):
                self.run_main(args, runner=OSError("missing converter"))
            self.assertEqual(rules.readlink(), Path("previous.uc"))

    def test_skipped_port_does_not_count_previous_success(self):
        self.out.mkdir()
        history = self.out / "roster_report.json"
        history.write_text('{"PortA":{"ok":true}}')
        with patch.dict(self.ENTRY, xmp="test.ukx"):
            _, calls, text = self.run_main(["--out", str(self.out), "--only", "PortA", "--golem-bake"])
        self.assertEqual(calls, [])
        self.assertIn("skip", text)
        self.assertIn("DONE: 0 of 0", text)
        self.assertTrue(json.loads(history.read_text())["PortA"]["ok"])

    def test_portcheck_config_skipped_without_compile(self):
        code, _, text = self.run_main(["--out", str(self.out), "--ut2004", str(self.ref)])
        self.assertEqual(code, 0)
        self.assertFalse((self.out / "portcheck.toml").exists())
        self.assertIn("portcheck.toml not written", text)

    def test_staged_run_removes_stale_portcheck_config(self):
        self.out.mkdir()
        stale = self.out / "portcheck.toml"
        stale.write_text('name = "Unrealizer ports in ref"\n')
        self.run_main(["--out", str(self.out), "--ut2004", str(self.ref)])
        self.assertFalse(stale.exists())
        stale.write_text("hand made")
        self.run_main(["--out", str(self.out), "--ut2004", str(self.ref)])
        self.assertTrue(stale.exists())

    def test_portcheck_config_points_at_compiled_install(self):
        self.run_main(["--out", str(self.out), "--ut2004", str(self.ref), "--compile"], install=self.ref)
        toml = (self.out / "portcheck.toml").read_text()
        self.assertIn(str(self.ref / "System/PortA.u"), toml)


class RegisterU2Tests(unittest.TestCase):
    def test_xmp_uses_stock_ka_and_relative_gems_use_character_root(self):
        pvs = roster.pvs
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            (root / "Test.uc").write_text("class Test extends xVoicePack;\n")
            with patch.object(roster, "U2_CHARS", root), patch.multiple(
                pvs, U2=root, PORTS={}, FX={}, RAGDOLLS={}
            ):
                expected = {
                    f"U2{role}{team}SB": (pvs.STOCK_KA, "Male2")
                    for role in ("Ranger", "Tech", "Gunner") for team in "AB"
                }
                expected["U2DaltonSB"] = (root / "Player/PlayerRagdoll.gem", "PlayerRagdoll")
                for port, (path, asset) in expected.items():
                    with self.subTest(port=port):
                        entry = roster.UNREAL2[port]
                        rec = {"Voice": "Test", "species": "Test", "Mesh": entry["pack"]}
                        roster.register_u2(port, entry, rec)
                        self.assertEqual(pvs.RAGDOLLS[port], (path, asset, []))
                        self.assertEqual(pvs.ragdoll_source(port), {
                            "ka": str(path), "asset": asset, "chains": [],
                        })
