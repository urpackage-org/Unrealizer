# SPDX-License-Identifier: GPL-3.0-or-later
"""Synthetic package summaries and export tables."""

import contextlib
import importlib
import io
import struct
import unittest

probe = importlib.import_module("scripts.probe-package")


class ProbeTests(unittest.TestCase):
    def test_summary_table_offsets(self):
        for legacy, ue4, ue5, editor in [(-7, 522, 0, False), (-7, 522, 0, True),
                                         (-7, 0, 0, False), (-8, 522, 1008, True),
                                         (-9, 522, 1016, False)]:
            data = struct.pack("<iii", legacy, 0, ue4)
            if ue5:
                data += struct.pack("<i", ue5)
            data += bytes(4)  # licensee
            if ue5 >= 1016:
                data += bytes(20) + struct.pack("<ii", 800, 0)
            else:
                data += struct.pack("<ii", 0, 800)
            data += struct.pack("<iIii", 0, 0 if editor else 0x80000000, 5, 200)
            if ue5:
                data += struct.pack("<ii", 6, 240)
            if editor:
                data += struct.pack("<i4s", 4, b"loc\0")
            data += struct.pack("<6i", 0, 0, 2, 400, 3, 608)
            with self.subTest(legacy=legacy, editor=editor, ue4=ue4), contextlib.redirect_stdout(io.StringIO()) as out:
                probe.dump_ue4(probe.Cursor(data), legacy, 0, 0)
                self.assertIn("exports: 2 at 400", out.getvalue())
                self.assertIn("imports: 3 at 608", out.getvalue())

    def test_complete_export_records(self):
        for ue4, ue5, flags, stride in [(522, 0, 0, 104), (522, 1018, 0, 112),
                                        (522, 1018, 0x2000, 96), (504, 0, 0, 72)]:
            records = []
            for n in (1, 2):
                prefix = (struct.pack("<5iIii", -n, 0, 0, n, 0, 0, n * 10, n * 100) if ue4 == 504 else
                          struct.pack("<6iIqq", -n, 0, 0, 0, n, 0, 0, n * 10, n * 100))
                records.append(prefix.ljust(stride, b"\0"))
            cursor = probe.Cursor(b"".join(records))
            with self.subTest(stride=stride), contextlib.redirect_stdout(io.StringIO()) as out:
                probe.dump_ue4_exports(cursor, 0, 2, 2, ue4, ue5, flags)
                self.assertIn("[1] name_idx=2 class=-2 size=20 serial=200", out.getvalue())
                self.assertEqual(cursor.off, 2 * stride)
