"""Unreal II voice specs and release records from synthetic pack files."""

from pathlib import Path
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
