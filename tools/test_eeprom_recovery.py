"""Host-side tests; synthetic data is never intended for flashing a Pi."""
import tempfile
import unittest
from pathlib import Path

import eeprom_recovery as er


class RecoveryTests(unittest.TestCase):
    def test_profiles(self):
        self.assertEqual(er.profile("0xf21", 120000, 2)["BOOT_ORDER"], "0xf21")
        for args in [("0xf41", 120000, 2), ("0xf21", 4999, 2), ("0xf21", 120000, -1)]:
            with self.assertRaises(ValueError):
                er.profile(*args)

    def test_config_preserves_unrelated(self):
        wanted = er.profile("0xf21", 120000, 2)
        text = er.rewrite_config("# comment\nBOOT_UART=1\nBOOT_ORDER=0xf41\n[all]\nTFTP_IP=10.0.0.1\n", wanted)
        self.assertIn("BOOT_UART=1", text)
        self.assertIn("TFTP_IP=10.0.0.1", text)
        self.assertEqual(text.count("BOOT_ORDER="), 1)
        self.assertIn("TFTP_FILE_TIMEOUT=120000", text)
        self.assertIn("NET_BOOT_MAX_RETRIES=2", text)

    def test_reject_unsafe_configs(self):
        wanted = er.profile("0xf21", 120000, 2)
        for text in ["SIGNED_BOOT=1\n", "[pi4]\nBOOT_ORDER=0xf41\n", "[none]\nNET_BOOT_MAX_RETRIES=4\n"]:
            with self.assertRaises(ValueError):
                er.rewrite_config(text, wanted)
        with self.assertRaises(ValueError):
            er.text_config(b"\x00\x00")
        with self.assertRaises(ValueError):
            er.text_config(b"BOOT_ORDER=0xf21\x01")

    def test_checksum(self):
        image = b"test image"
        er.verified_signature((er.digest(image) + "\ntarget-soc: 2711\n").encode(), image, 2711)
        for bad in ["0" * 64, er.digest(image) + "\ntarget-soc: 2712\n", er.digest(image) + "\nRSA signature"]:
            with self.assertRaises(ValueError):
                er.verified_signature(bad.encode(), image, 2711)

    def test_prepare_with_mock_official_tool(self):
        # Mock only tests orchestration and checksum verification, not the
        # real EEPROM binary format or Raspberry Pi firmware.
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / "source"
            source.mkdir()
            image = b"BOOT_ORDER=0xf41\nBOOT_UART=1\n".ljust(512 * 1024, b"\x00")
            (source / "pieeprom.bin").write_bytes(image)
            (source / "recovery.bin").write_bytes(b"synthetic recovery")
            (source / "pieeprom.sig").write_text(er.digest(image) + "\n")
            tool = root / "fake_tool.py"
            tool.write_text(
                "import sys\nfrom pathlib import Path\n"
                "a=sys.argv[1:]\n"
                "if '--config' in a:\n"
                "    Path(a[3]).write_bytes(Path(a[1]).read_bytes().ljust(Path(a[4]).stat().st_size,b'\\x00'))\n"
                "else:\n    sys.stdout.buffer.write(Path(a[0]).read_bytes().rstrip(b'\\x00'))\n"
            )
            output = root / "output"
            er.prepare(tool, source, output, "pi4", "0xf21", 120000, 2)
            self.assertEqual((source / "pieeprom.bin").read_bytes(), image)
            self.assertEqual((output / "pieeprom.bin").stat().st_size, len(image))
            self.assertIn("BOOT_ORDER=0xf21", (output / "BOOTCONF.TXT").read_text())
            self.assertIn("BOOT_ORDER=0xf41", (output / "ORIGCONF.TXT").read_text())
            self.assertTrue((output / "pieeprom.sig").read_text().startswith(er.digest((output / "pieeprom.bin").read_bytes())))
            self.assertFalse((output / "config.txt").exists())
            with self.assertRaises(ValueError):
                er.prepare(tool, source, root / "wrong", "pi5", "0xf21", 120000, 2)
            image5 = image.ljust(2 * 1024 * 1024, b"\x00")
            (source / "pieeprom.bin").write_bytes(image5)
            (source / "pieeprom.sig").write_text(er.digest(image5) + "\nts: 123\ntarget-soc: 2712\n")
            output5 = root / "output5"
            er.prepare(tool, source, output5, "pi5", "0xf12", 120000, 2)
            self.assertEqual((output5 / "pieeprom.bin").stat().st_size, len(image5))
            self.assertIn("target-soc: 2712", (output5 / "pieeprom.sig").read_text())
            self.assertIn("BOOT_ORDER=0xf12", (output5 / "BOOTCONF.TXT").read_text())

    def test_refuse_readback_mismatch(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / "source"
            source.mkdir()
            image = b"BOOT_ORDER=0xf41\n".ljust(512 * 1024, b"\x00")
            (source / "pieeprom.bin").write_bytes(image)
            (source / "recovery.bin").write_bytes(b"synthetic recovery")
            (source / "pieeprom.sig").write_text(er.digest(image))
            tool = root / "bad_tool.py"
            tool.write_text(
                "import sys\nfrom pathlib import Path\n"
                "a=sys.argv[1:]\n"
                "if '--config' in a:\n    Path(a[3]).write_bytes(Path(a[4]).read_bytes())\n"
                "else:\n    sys.stdout.buffer.write(Path(a[0]).read_bytes().rstrip(b'\\x00'))\n"
            )
            output = root / "output"
            with self.assertRaisesRegex(ValueError, "readback"):
                er.prepare(tool, source, output, "pi4", "0xf21", 120000, 2)
            self.assertFalse((output / "pieeprom.sig").exists())


if __name__ == "__main__":
    unittest.main()
