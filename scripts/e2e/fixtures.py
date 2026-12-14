#!/usr/bin/env python3
"""Deterministic synthetic binary fixture generators for Unrealizer E2E tests.

All generators use only the Python standard library and write strictly into
caller-specified output directories (never into ``test-assets/`` or NAS roots).
"""

from __future__ import annotations

from pathlib import Path
import struct

PACKAGE_FILE_TAG = 0x9E2A83C1
DEFAULT_TEST_AES_KEY = bytes(range(32))
DEFAULT_TEST_AES_KEY_HEX = "0x" + DEFAULT_TEST_AES_KEY.hex()

# ---------------------------------------------------------------------------
# Pure-Python AES-256 (FIPS-197) + ECB / CTR modes (zero third-party deps)
# ---------------------------------------------------------------------------

_SBOX = (
    0x63, 0x7C, 0x77, 0x7B, 0xF2, 0x6B, 0x6F, 0xC5, 0x30, 0x01, 0x67, 0x2B, 0xFE, 0xD7, 0xAB, 0x76,
    0xCA, 0x82, 0xC9, 0x7D, 0xFA, 0x59, 0x47, 0xF0, 0xAD, 0xD4, 0xA2, 0xAF, 0x9C, 0xA4, 0x72, 0xC0,
    0xB7, 0xFD, 0x93, 0x26, 0x36, 0x3F, 0xF7, 0xCC, 0x34, 0xA5, 0xE5, 0xF1, 0x71, 0xD8, 0x31, 0x15,
    0x04, 0xC7, 0x23, 0xC3, 0x18, 0x96, 0x05, 0x9A, 0x07, 0x12, 0x80, 0xE2, 0xEB, 0x27, 0xB2, 0x75,
    0x09, 0x83, 0x2C, 0x1A, 0x1B, 0x6E, 0x5A, 0xA0, 0x52, 0x3B, 0xD6, 0xB3, 0x29, 0xE3, 0x2F, 0x84,
    0x53, 0xD1, 0x00, 0xED, 0x20, 0xFC, 0xB1, 0x5B, 0x6A, 0xCB, 0xBE, 0x39, 0x4A, 0x4C, 0x58, 0xCF,
    0xD0, 0xEF, 0xAA, 0xFB, 0x43, 0x4D, 0x33, 0x85, 0x45, 0xF9, 0x02, 0x7F, 0x50, 0x3C, 0x9F, 0xA8,
    0x51, 0xA3, 0x40, 0x8F, 0x92, 0x9D, 0x38, 0xF5, 0xBC, 0xB6, 0xDA, 0x21, 0x10, 0xFF, 0xF3, 0xD2,
    0xCD, 0x0C, 0x13, 0xEC, 0x5F, 0x97, 0x44, 0x17, 0xC4, 0xA7, 0x7E, 0x3D, 0x64, 0x5D, 0x19, 0x73,
    0x60, 0x81, 0x4F, 0xDC, 0x22, 0x2A, 0x90, 0x88, 0x46, 0xEE, 0xB8, 0x14, 0xDE, 0x5E, 0x0B, 0xDB,
    0xE0, 0x32, 0x3A, 0x0A, 0x49, 0x06, 0x24, 0x5C, 0xC2, 0xD3, 0xAC, 0x62, 0x91, 0x95, 0xE4, 0x79,
    0xE7, 0xC8, 0x37, 0x6D, 0x8D, 0xD5, 0x4E, 0xA9, 0x6C, 0x56, 0xF4, 0xEA, 0x65, 0x7A, 0xAE, 0x08,
    0xBA, 0x78, 0x25, 0x2E, 0x1C, 0xA6, 0xB4, 0xC6, 0xE8, 0xDD, 0x74, 0x1F, 0x4B, 0xBD, 0x8B, 0x8A,
    0x70, 0x3E, 0xB5, 0x66, 0x48, 0x03, 0xF6, 0x0E, 0x61, 0x35, 0x57, 0xB9, 0x86, 0xC1, 0x1D, 0x9E,
    0xE1, 0xF8, 0x98, 0x11, 0x69, 0xD9, 0x8E, 0x94, 0x9B, 0x1E, 0x87, 0xE9, 0xCE, 0x55, 0x28, 0xDF,
    0x8C, 0xA1, 0x89, 0x0D, 0xBF, 0xE6, 0x42, 0x68, 0x41, 0x99, 0x2D, 0x0F, 0xB0, 0x54, 0xBB, 0x16,
)

_RCON = (0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80, 0x1B, 0x36)


def _xtime(a: int) -> int:
    return ((a << 1) ^ 0x1B) & 0xFF if (a & 0x80) else (a << 1)


def _aes256_key_expansion(key: bytes) -> list[bytes]:
    if len(key) != 32:
        raise ValueError(f"AES-256 requires a 32-byte key, got {len(key)}")
    w = [list(key[i : i + 4]) for i in range(0, 32, 4)]
    for i in range(8, 60):
        temp = list(w[i - 1])
        if i % 8 == 0:
            temp = [_SBOX[temp[1]] ^ _RCON[(i // 8) - 1], _SBOX[temp[2]], _SBOX[temp[3]], _SBOX[temp[0]]]
        elif i % 8 == 4:
            temp = [_SBOX[b] for b in temp]
        prev = w[i - 8]
        w.append([prev[j] ^ temp[j] for j in range(4)])
    return [bytes(b for word in w[r * 4 : r * 4 + 4] for b in word) for r in range(15)]


def aes256_encrypt_block(key: bytes, block: bytes) -> bytes:
    """Encrypt a single 16-byte block with AES-256 (FIPS-197)."""
    if len(block) != 16:
        raise ValueError(f"AES block must be 16 bytes, got {len(block)}")
    rkeys = _aes256_key_expansion(key)
    state = [block[i] ^ rkeys[0][i] for i in range(16)]

    for rnd in range(1, 15):
        # SubBytes
        s = [_SBOX[b] for b in state]
        # ShiftRows (column-major 4x4)
        s = [
            s[0], s[5], s[10], s[15],
            s[4], s[9], s[14], s[3],
            s[8], s[13], s[2], s[7],
            s[12], s[1], s[6], s[11],
        ]
        if rnd < 14:
            # MixColumns
            out = [0] * 16
            for col in range(4):
                c0, c1, c2, c3 = s[col * 4 : col * 4 + 4]
                t = c0 ^ c1 ^ c2 ^ c3
                out[col * 4 + 0] = c0 ^ t ^ _xtime(c0 ^ c1)
                out[col * 4 + 1] = c1 ^ t ^ _xtime(c1 ^ c2)
                out[col * 4 + 2] = c2 ^ t ^ _xtime(c2 ^ c3)
                out[col * 4 + 3] = c3 ^ t ^ _xtime(c3 ^ c0)
            s = out
        rk = rkeys[rnd]
        state = [s[i] ^ rk[i] for i in range(16)]
    return bytes(state)


def aes256_ecb_encrypt(key: bytes, data: bytes) -> bytes:
    """AES-256-ECB encrypt data (must be a multiple of 16 bytes, or zero-padded)."""
    rem = len(data) % 16
    if rem:
        data = data + b"\x00" * (16 - rem)
    return b"".join(aes256_encrypt_block(key, data[i : i + 16]) for i in range(0, len(data), 16))


def aes256_ctr_crypt(key: bytes, iv: bytes, data: bytes, initial_counter: int = 0) -> bytes:
    """AES-256-CTR encrypt/decrypt using a 12-byte nonce + 32-bit big-endian counter (or 16-byte IV)."""
    if len(iv) not in (12, 16):
        raise ValueError(f"CTR IV must be 12 or 16 bytes, got {len(iv)}")
    out = bytearray(len(data))
    ctr = initial_counter
    offset = 0
    while offset < len(data):
        if len(iv) == 12:
            counter_block = iv + struct.pack(">I", ctr & 0xFFFFFFFF)
        else:
            base = int.from_bytes(iv, "big")
            counter_block = ((base + ctr) & ((1 << 128) - 1)).to_bytes(16, "big")
        keystream = aes256_encrypt_block(key, counter_block)
        chunk = data[offset : offset + 16]
        for i, b in enumerate(chunk):
            out[offset + i] = b ^ keystream[i]
        offset += len(chunk)
        ctr += 1
    return bytes(out)


# ---------------------------------------------------------------------------
# Binary writer helpers & UE4/UE5 `.uasset` package builder
# ---------------------------------------------------------------------------


def _fstring(text: str) -> bytes:
    if not text:
        return struct.pack("<i", 0)
    raw = text.encode("ascii") + b"\x00"
    return struct.pack("<i", len(raw)) + raw


def _be40(val: int) -> bytes:
    return val.to_bytes(5, "big")


def _inline_bulk_data(payload: bytes, flags: int = 0x40) -> bytes:
    return (
        struct.pack("<IiIq", flags, len(payload), len(payload), 0)
        + payload
    )


class Ue45PackageBuilder:
    """Builds minimal single-file UE4/UE5 `.uasset` packages matching `fixtures.rs`."""

    def __init__(
        self,
        *,
        legacy_version: int = -8,
        ue4_version: int = 522,
        ue5_version: int = 1008,
        cooked: bool = True,
    ) -> None:
        self.legacy_version = legacy_version
        self.ue4_version = ue4_version
        self.ue5_version = ue5_version
        self.package_flags = 0x8000_0000 if cooked else 0
        self.cooked = cooked
        self.names: list[str] = ["None", "/Script/CoreUObject", "Class"]
        self._name_idx: dict[str, int] = {n: i for i, n in enumerate(self.names)}
        self.imports: list[tuple[str, str, int, str]] = []
        self.exports: list[tuple[int, str, bytes]] = []

    def name(self, text: str) -> int:
        idx = self._name_idx.get(text)
        if idx is None:
            idx = len(self.names)
            self.names.append(text)
            self._name_idx[text] = idx
        return idx

    def fname(self, text: str, number: int = 0) -> bytes:
        return struct.pack("<ii", self.name(text), number)

    def add_import(self, class_pkg: str, class_name: str, object_name: str, outer: int = 0) -> int:
        self.name(class_pkg)
        self.name(class_name)
        self.name(object_name)
        self.imports.append((class_pkg, class_name, outer, object_name))
        return -len(self.imports)

    def add_export(self, class_ref: int, object_name: str, body: bytes) -> int:
        self.name(object_name)
        self.exports.append((class_ref, object_name, body))
        return len(self.exports)

    def prop_int(self, prop_name: str, val: int) -> bytes:
        return (
            self.fname(prop_name)
            + self.fname("IntProperty")
            + struct.pack("<ii", 4, 0)
            + b"\x00"
            + struct.pack("<i", val)
        )

    def prop_float(self, prop_name: str, val: float) -> bytes:
        return (
            self.fname(prop_name)
            + self.fname("FloatProperty")
            + struct.pack("<ii", 4, 0)
            + b"\x00"
            + struct.pack("<f", val)
        )

    def prop_bool(self, prop_name: str, val: bool) -> bytes:
        return (
            self.fname(prop_name)
            + self.fname("BoolProperty")
            + struct.pack("<ii", 0, 0)
            + struct.pack("<BB", 1 if val else 0, 0)
        )

    def prop_name(self, prop_name: str, val: str) -> bytes:
        return (
            self.fname(prop_name)
            + self.fname("NameProperty")
            + struct.pack("<ii", 8, 0)
            + b"\x00"
            + self.fname(val)
        )

    def prop_enum(self, prop_name: str, enum_name: str, val: str) -> bytes:
        return (
            self.fname(prop_name)
            + self.fname("EnumProperty")
            + struct.pack("<ii", 8, 0)
            + self.fname(enum_name)
            + b"\x00"
            + self.fname(val)
        )

    def prop_object(self, prop_name: str, obj_ref: int) -> bytes:
        return (
            self.fname(prop_name)
            + self.fname("ObjectProperty")
            + struct.pack("<ii", 4, 0)
            + b"\x00"
            + struct.pack("<i", obj_ref)
        )

    def prop_array(self, prop_name: str, inner_type: str, count: int, items: bytes) -> bytes:
        return (
            self.fname(prop_name)
            + self.fname("ArrayProperty")
            + struct.pack("<ii", 4 + len(items), 0)
            + self.fname(inner_type)
            + struct.pack("<Bi", 0, count)
            + items
        )

    def prop_struct(self, prop_name: str, struct_name: str, inner_bytes: bytes) -> bytes:
        return (
            self.fname(prop_name)
            + self.fname("StructProperty")
            + struct.pack("<ii", len(inner_bytes), 0)
            + self.fname(struct_name)
            + (b"\x00" * 16)
            + b"\x00"
            + inner_bytes
        )

    def prop_struct_array(self, prop_name: str, struct_name: str, items: list[bytes]) -> bytes:
        body = bytearray(struct.pack("<i", len(items)))
        total_items_size = sum(len(item) for item in items)
        body += (
            self.fname(prop_name)
            + self.fname("StructProperty")
            + struct.pack("<q", total_items_size)
            + self.fname(struct_name)
            + (b"\x00" * 16)
            + b"\x00"
        )
        for item in items:
            body += item
        return (
            self.fname(prop_name)
            + self.fname("ArrayProperty")
            + struct.pack("<ii", len(body), 0)
            + self.fname("StructProperty")
            + b"\x00"
            + bytes(body)
        )

    def _write_summary(
        self,
        total_header_size: int,
        name_offset: int,
        import_offset: int,
        export_offset: int,
        depends_offset: int,
    ) -> bytes:
        ue4, ue5 = self.ue4_version, self.ue5_version
        editor = (self.package_flags & 0x8000_0000) == 0
        out = bytearray()
        out += struct.pack("<Ii", PACKAGE_FILE_TAG, self.legacy_version)
        if self.legacy_version != -4:
            out += struct.pack("<i", 864)
        out += struct.pack("<i", ue4)
        if self.legacy_version <= -8:
            out += struct.pack("<i", ue5)
        out += struct.pack("<ii", 0, 0)  # FileVersionLicenseeUE, custom_version_count
        out += struct.pack("<i", total_header_size)
        out += _fstring("None")
        out += struct.pack("<Iii", self.package_flags, len(self.names), name_offset)
        if ue5 >= 1008:
            out += struct.pack("<ii", 0, 0)
        if editor and ue4 >= 516:
            out += _fstring("")
        if ue4 >= 459:
            out += struct.pack("<ii", 0, 0)
        out += struct.pack("<iiii", len(self.exports), export_offset, len(self.imports), import_offset)
        out += struct.pack("<i", depends_offset)
        if ue4 >= 384:
            out += struct.pack("<ii", 0, 0)
        if ue4 >= 510:
            out += struct.pack("<i", 0)
        out += struct.pack("<i", 0)  # ThumbnailTableOffset
        if ue5 < 1016:
            out += b"\x00" * 16
        if editor and ue4 >= 518:
            out += b"\x00" * 16
        out += struct.pack("<iii", 1, len(self.exports), len(self.names))
        eng_str = _fstring("++UE4+Release-4.27")
        for _ in range(2):
            out += struct.pack("<HHHI", 4, 27, 0, 0) + eng_str
        out += struct.pack("<IiIi", 0, 0, 0, 0)
        out += struct.pack("<iqiiii", 0, 0, 0, 0, 0, 0)
        if ue5 >= 1001:
            out += struct.pack("<i", 0)
        if ue5 >= 1002:
            out += struct.pack("<q", 0)
        return bytes(out)

    def build(self) -> bytes:
        summary_len = len(self._write_summary(0, 0, 0, 0, 0))
        buf = bytearray(b"\x00" * summary_len)
        name_offset = len(buf)
        for nm in self.names:
            buf += _fstring(nm) + struct.pack("<HH", 0, 0)

        import_offset = len(buf)
        for cp, cn, outer, on in self.imports:
            buf += self.fname(cp) + self.fname(cn) + struct.pack("<i", outer) + self.fname(on)
            if self.cooked is False and self.ue4_version >= 520:
                buf += self.fname("None")
            if self.ue5_version >= 1003:
                buf += struct.pack("<i", 0)

        export_entry_size = len(self._serialize_export_entry(0, "None", 0, 0))
        export_offset = len(buf)
        buf += b"\x00" * (export_entry_size * len(self.exports))
        depends_offset = len(buf)
        total_header_size = depends_offset

        serial_entries: list[bytes] = []
        for class_ref, obj_name, body in self.exports:
            serial_off = len(buf)
            buf += body
            serial_entries.append(
                self._serialize_export_entry(class_ref, obj_name, len(body), serial_off)
            )

        for idx, entry_bytes in enumerate(serial_entries):
            pos = export_offset + idx * export_entry_size
            buf[pos : pos + export_entry_size] = entry_bytes

        summary = self._write_summary(
            total_header_size, name_offset, import_offset, export_offset, depends_offset
        )
        buf[:summary_len] = summary
        return bytes(buf)

    def _serialize_export_entry(
        self, class_ref: int, obj_name: str, serial_size: int, serial_offset: int
    ) -> bytes:
        ue4, ue5 = self.ue4_version, self.ue5_version
        out = bytearray()
        out += struct.pack("<ii", class_ref, 0)
        if ue4 >= 508:
            out += struct.pack("<i", 0)
        out += struct.pack("<i", 0)  # outer
        out += self.fname(obj_name)
        out += struct.pack("<I", 0)  # object flags
        if ue4 >= 511:
            out += struct.pack("<qq", serial_size, serial_offset)
        else:
            out += struct.pack("<ii", serial_size, serial_offset)
        out += b"\x00" * 12  # bForcedExport, bNotForClient, bNotForServer
        if ue5 < 1005:
            out += b"\x00" * 16
        if ue5 >= 1006:
            out += struct.pack("<i", 0)
        out += struct.pack("<I", 0)  # PackageFlags
        if ue4 >= 365:
            out += struct.pack("<i", 0)
        if ue4 >= 485:
            out += struct.pack("<i", 1)
        if ue5 >= 1003:
            out += struct.pack("<i", 0)
        if ue4 >= 507:
            out += b"\x00" * 20
        return bytes(out)


# ---------------------------------------------------------------------------
# Fixture A: UE 5.6+ AES-CTR IoStore (`synth_ctr.utoc` + `synth_ctr.ucas`)
# ---------------------------------------------------------------------------


def write_fixture_iostore_aes_ctr(
    out_dir: Path,
    *,
    indexed: bool = True,
    stem: str | None = None,
    key: bytes = DEFAULT_TEST_AES_KEY,
    wrong_iv: bool = False,
) -> dict[str, object]:
    """Generate a UE 5.6+ AES-CTR IoStore pair (.utoc + .ucas)."""
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    name = stem or ("synth_ctr" if indexed else "synth_ctr_unindexed")
    utoc_path = out_dir / f"{name}.utoc"
    ucas_path = out_dir / f"{name}.ucas"

    pkg_builder = Ue45PackageBuilder(legacy_version=-8, ue4_version=522, ue5_version=1008, cooked=False)
    cls_tex = pkg_builder.add_import("/Script/Engine", "Class", "Texture2D")
    props = (
        pkg_builder.prop_struct(
            "Source",
            "TextureSource",
            pkg_builder.prop_int("SizeX", 2)
            + pkg_builder.prop_int("SizeY", 2)
            + pkg_builder.prop_int("NumSlices", 1)
            + pkg_builder.prop_enum("Format", "ETextureSourceFormat", "TSF_BGRA8")
            + pkg_builder.prop_bool("bPNGCompressed", False)
            + pkg_builder.fname("None"),
        )
        + pkg_builder.fname("None")
    )
    pixels = bytes([0, 0, 255, 255, 0, 255, 0, 255, 255, 0, 0, 255, 255, 255, 255, 255])
    plaintext_payload = _build_texture_source_package(pkg_builder, cls_tex, "SynthCtrTex", props, pixels)

    iv_block0 = bytes(range(0x10, 0x1C))
    iv_index = bytes(range(0x20, 0x2C))
    enc_payload = aes256_ctr_crypt(key, iv_block0, plaintext_payload)
    # Pad .ucas chunk on disk to 16-byte alignment while tracking exact payload size.
    ucas_bytes = enc_payload + (b"\x00" * ((16 - (len(enc_payload) % 16)) % 16))
    ucas_path.write_bytes(ucas_bytes)

    enc_index = b""
    if indexed:
        raw_index = bytearray()
        raw_index += _fstring("../../../Game/")
        raw_index += struct.pack("<i", 1)  # dir_count
        raw_index += struct.pack("<IIII", 0xFFFFFFFF, 0xFFFFFFFF, 0xFFFFFFFF, 0)
        raw_index += struct.pack("<i", 1)  # file_count
        raw_index += struct.pack("<III", 0, 0xFFFFFFFF, 0)
        raw_index += struct.pack("<i", 1)  # string_count
        raw_index += _fstring("SynthCtr.uasset")
        iv_for_idx = bytes(12) if wrong_iv else iv_index
        enc_index = aes256_ctr_crypt(key, iv_for_idx, bytes(raw_index))

    flags = 0x0A if indexed else 0x02  # FLAG_ENCRYPTED | FLAG_INDEXED
    header = bytearray(144)
    header[0:16] = b"-==--==--==--==-"
    header[16] = 10  # VER_CONTAINER_ENCRYPTION_METHOD
    struct.pack_into(
        "<IIIIIIIIQ",
        header,
        20,
        144,  # header_size
        1,  # entry_count
        1,  # block_count
        12,  # block_entry_size
        0,  # method_count
        32,  # method_len
        65536,  # compression_block_size
        len(enc_index),  # directory_index_size
        1,  # partition_count
    )
    struct.pack_into("<Q", header, 56, 0x1122334455667788)
    header[64:80] = b"\xAA" * 16
    header[80] = flags
    header[81] = 2  # AES_CTR
    iv_count = 1 + (1 if indexed else 0)  # 1 compression block + optional directory index IV
    struct.pack_into("<HIQI", header, 82, 0, 0, 0, 0)
    struct.pack_into("<II", header, 100, 0, iv_count)

    chunk_id = struct.pack("<Q", 0x0102030405060708) + struct.pack(">H", 0) + bytes([0, 1])
    chunk_off_len = _be40(0) + _be40(len(plaintext_payload))
    off_size = 0 | (len(enc_payload) << 40)
    size_method = len(plaintext_payload) | (0 << 24)
    comp_block = struct.pack("<QI", off_size, size_method)
    ivs = iv_block0 + (iv_index if indexed else b"")

    utoc_path.write_bytes(bytes(header) + chunk_id + chunk_off_len + comp_block + ivs + enc_index)
    return {
        "utoc": utoc_path,
        "ucas": ucas_path,
        "key_hex": "0x" + key.hex(),
        "iv_block0": iv_block0,
        "iv_index": iv_index,
        "indexed": indexed,
        "payload_len": len(plaintext_payload),
    }


# ---------------------------------------------------------------------------
# Fixture B: ACL stripped-keyframe and database-split animations
# ---------------------------------------------------------------------------


def _acl_raw_buffer(payload: bytes) -> bytes:
    checksum = 2166136261
    for byte in payload:
        checksum = ((checksum ^ byte) * 16777619) & 0xFFFFFFFF  # ACL hash32 (FNV-1a)
    return struct.pack("<II", len(payload) + 8, checksum) + payload


def _build_acl_header_blob(*, has_stripped: bool = False, has_database: bool = False) -> bytes:
    """Build a v10 qvvf clip with one animated translation track and four frames."""
    misc_packed = (int(has_database) << 8) | (int(has_stripped) << 10)
    sparse = has_stripped or has_database
    db_header = struct.pack("<I", 0) if has_database else b""  # Database clip header offset
    segment_header_offset = 52 + len(db_header)
    sub_types_offset = segment_header_offset + (20 if sparse else 16)
    sample_data_offset = sub_types_offset + 8

    tracks = struct.pack("<IHBBIIfI", 0xAC11AC11, 10, 0, 12, 1, 4, 30.0, misc_packed)
    tracks += struct.pack(
        "<13I",
        1,  # num_segments
        0, 0, 1, 0,  # Animated variable, rotation, translation, and scale tracks
        0, 0, 0,  # Constant rotation, translation, and scale tracks
        52 if has_database else 0,
        segment_header_offset,
        sub_types_offset,
        sample_data_offset,  # const_data_rel (empty)
        sample_data_offset,  # clip_range_rel (empty)
    )
    tracks += db_header
    # Pose, rotation and translation bit sizes, followed by the sample offset.
    tracks += struct.pack("<4I", 96, 0, 96, sample_data_offset)
    if sparse:
        tracks += struct.pack("<I", 0x90000000)  # MSB-first sample mask: frames 0 and 3
    tracks += struct.pack("<II", 0, 2 << 30)  # Default rotation, animated translation
    for x in ((0.0, 30.0) if sparse else (0.0, 10.0, 20.0, 30.0)):
        tracks += struct.pack(">3f", x, 0.0, 0.0)
    return _acl_raw_buffer(tracks)


def _wrap_anim_uasset(
    acl_payload: bytes, obj_name: str = "SynthAclAnim", *, database_name: str | None = None
) -> bytes:
    b = Ue45PackageBuilder(legacy_version=-7, ue4_version=522, ue5_version=0, cooked=True)
    cls_skel = b.add_import("/Script/Engine", "Class", "Skeleton")
    cls_anim = b.add_import("/Script/Engine", "Class", "AnimSequence")

    # Export 1: minimal USkeleton with 1 bone ("Root")
    skel_props = b.fname("None") + struct.pack("<i", 0)
    skel_body = bytearray(skel_props)
    skel_body += struct.pack("<i", 1)  # RawRefBoneInfo count = 1
    skel_body += b.fname("Root") + struct.pack("<i", -1)  # name, parent=-1 (cooked ue4>=310)
    skel_body += struct.pack("<i", 1)  # RawRefBonePose count = 1
    skel_body += struct.pack("<10f", 0, 0, 0, 1, 0, 0, 0, 1, 1, 1)  # FTransform
    skel_body += struct.pack("<i", 1)  # NameToIndexMap count = 1
    skel_body += b.fname("Root") + struct.pack("<i", 0)
    skel_ref = b.add_export(cls_skel, "SynthSkeleton", bytes(skel_body))

    settings_prop = b""
    bone_codec = "AnimBoneCompressionCodec_ACL"
    if database_name is not None:
        bone_codec = "AnimBoneCompressionCodec_ACLDatabase"
        db_package = b.add_import("/Script/CoreUObject", "Package", f"/Game/{database_name}")
        db_asset = b.add_import(
            "/Script/ACLPlugin", "AnimationCompressionLibraryDatabase", database_name, db_package,
        )
        cls_codec = b.add_import("/Script/ACLPlugin", "Class", bone_codec)
        cls_settings = b.add_import("/Script/Engine", "Class", "AnimBoneCompressionSettings")
        codec_props = b.prop_object("DatabaseAsset", db_asset) + b.fname("None")
        codec = b.add_export(cls_codec, "SynthAclCodec", codec_props)
        settings_props = b.prop_array("Codecs", "ObjectProperty", 1, struct.pack("<i", codec))
        settings = b.add_export(cls_settings, "SynthAclSettings", settings_props + b.fname("None"))
        settings_prop = b.prop_object("BoneCompressionSettings", settings)

    anim_props = (
        b.prop_object("Skeleton", skel_ref)
        + settings_prop
        + b.prop_float("SequenceLength", 3.0 / 30.0)
        + b.prop_int("NumFrames", 4)
        + b.fname("None")
        + struct.pack("<i", 0)  # skip_object_guid
        + (b"\x00" * 16)  # UAnimationAsset::SkeletonGuid (ue4 >= 338)
    )
    anim_tail = bytearray(anim_props)
    anim_tail += struct.pack("<BB", 1, 0)  # UAnimSequenceBase FStripDataFlags (strip raw editor data)
    anim_tail += struct.pack("<i", 1)  # bSerializeCompressedData
    # SerializeCompressedData3
    anim_tail += struct.pack("<i", 0)  # RawSize
    anim_tail += struct.pack("<ii", 1, 0)  # TrackToSkeletonMapTable [0]
    anim_tail += struct.pack("<i", 0)  # CurveNames count
    anim_tail += struct.pack("<ii", len(acl_payload), 0)  # num_bytes, bUseBulkDataForLoad=0
    anim_tail += acl_payload
    anim_tail += _fstring(bone_codec)
    anim_tail += _fstring("")
    anim_tail += struct.pack("<i", 0)
    b.add_export(cls_anim, obj_name, bytes(anim_tail))
    return b.build()


def write_fixture_skel_mesh(out_dir: Path) -> Path:
    """Generate a minimal cooked UE4.27 `SkeletalMesh` (`Root` bone, 3 verts, 1 tri)."""
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    path = out_dir / "synth_skel_mesh.uasset"

    b = Ue45PackageBuilder(legacy_version=-7, ue4_version=522, ue5_version=0, cooked=True)
    cls_sm = b.add_import("/Script/Engine", "Class", "SkeletalMesh")

    body = bytearray()
    body += b.fname("None") + struct.pack("<i", 0)  # Props=None, skip_object_guid=0
    body += struct.pack("<H", 1)  # FStripDataFlags: editor LOD model stripped
    body += struct.pack("<7f", 0.0, 0.0, 0.0, 100.0, 100.0, 100.0, 173.2)  # ImportedBounds
    # read_materials: 1 slot
    body += struct.pack("<i", 1)
    body += struct.pack("<i", 0)  # material ref
    body += b.fname("Mat0")  # MaterialSlotName
    body += struct.pack("<i", 0)  # ImportedMaterialSlotName present = false
    body += b"\x00" * 24  # FMeshUVChannelInfo
    # read_ref_skeleton_into: 1 bone ("Root")
    body += struct.pack("<i", 1)
    body += b.fname("Root") + struct.pack("<i", -1)
    body += struct.pack("<i", 1)
    body += struct.pack("<10f", 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0)
    body += struct.pack("<i", 1)
    body += b.fname("Root") + struct.pack("<i", 0)
    # LODs (cooked=True, count=1, sv=18 >= 12, ue4>=4.26, <5.0)
    body += struct.pack("<ii", 1, 1)  # cooked=1, lod_count=1
    body += struct.pack("<BBii", 0, 0, 0, 1)  # strip, cooked_out=0, inlined=1
    body += struct.pack("<ih", 1, 0)  # RequiredBones [0]
    # read_sections: 1 section
    body += struct.pack("<i", 1)
    body += struct.pack("<BB", 0, 1)  # class_strip=1 (skip DupVertData)
    body += struct.pack("<hii", 0, 0, 1)  # material=0, first_index=0, tris=1
    body += struct.pack("<iBi", 0, 0, 1)  # bRecomputeTangent, mask, bCastShadow
    body += struct.pack("<Ii", 0, 0)  # base_vertex=0, ClothMappingData=0
    body += struct.pack("<iH", 1, 0)  # bone_map=[0]
    body += struct.pack("<iih", 3, 1, -1)  # vertices=3, MaxBoneInfluences=1, CorrespondClothAssetIndex=-1
    body += b"\x00" * 20  # ClothingData
    body += struct.pack("<i", 0)  # bDisabled=0
    body += struct.pack("<ih", 1, 0)  # ActiveBoneIndices [0]
    body += struct.pack("<i", 0)  # BuffersSize
    # Streamed LOD payload (inline)
    body += struct.pack("<H", 0)  # FStripDataFlags
    body += struct.pack("<Bii3H", 2, 2, 3, 0, 1, 2)  # FMultisizeIndexContainer
    # read_positions
    body += struct.pack("<iiii", 12, 3, 12, 3)
    body += struct.pack("<9f", 0.0, 0.0, 0.0, 100.0, 0.0, 0.0, 0.0, 100.0, 0.0)
    # read_static_vertices
    body += struct.pack("<Hiiii", 0, 1, 3, 1, 0)  # strip, uv_sets=1, n=3, full_uvs=1, high=0
    body += struct.pack("<ii", 8, 3) + (bytes([0x80, 0xFF, 0x80, 0x80, 0x80, 0x80, 0xFF, 0x80]) * 3)
    body += struct.pack("<ii", 8, 3) + struct.pack("<6f", 0.0, 0.0, 1.0, 0.0, 0.0, 1.0)
    # read_skin_weights (ue4>=4.25, <5.2)
    body += struct.pack("<HIIIII", 0, 0, 1, 1, 3, 0)  # strip, variable=0, max_infl=1, num_bones=1, verts=3, bone16=0
    body += struct.pack("<ii", 2, 3) + (b"\x00\xff" * 3)  # bone=0, weight=255
    body += struct.pack("<H", 2) + struct.pack("<i", 3)  # lookup stripped, NumVertices=3

    b.add_export(cls_sm, "SynthSkelMesh", bytes(body))
    path.write_bytes(b.build())
    return path


def write_fixture_acl_stripped(out_dir: Path) -> Path:
    """Generate `synth_acl_stripped.uasset` with `has_stripped_keyframes` flag set."""
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    path = out_dir / "synth_acl_stripped.uasset"
    acl_blob = _build_acl_header_blob(has_stripped=True)
    path.write_bytes(_wrap_anim_uasset(acl_blob, "SynthAclStripped"))
    return path


def write_fixture_acl_database(out_dir: Path) -> tuple[Path, Path]:
    """Generate `synth_acl_db_anim.uasset` + companion `synth_acl_db.uasset`."""
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    anim_path = out_dir / "synth_acl_db_anim.uasset"
    db_path = out_dir / "synth_acl_db.uasset"

    acl_blob = _build_acl_header_blob(has_database=True)

    # One inline medium-tier chunk holding frame 1 for the database clip.
    clip_hash = struct.unpack_from("<I", acl_blob, 4)[0]
    chunk_samples = struct.pack(">3f", 40.0, 0.0, 0.0)
    chunk_size = 32 + len(chunk_samples)
    chunk = struct.pack("<8I", 0, chunk_size, 1, clip_hash, 0x40000000, 32, 0, 8) + chunk_samples
    header = struct.pack(
        "<IHH12I", 0xAC11DB01, 10, 1,  # Tag, version, inline bulk
        1, 0, 4096, 1, 1, 64,  # Chunk counts, max chunk size, clips, segments, clip metadata offset
        len(chunk), 0, 72, 0xFFFFFFFF, 0, 0,  # Tier sizes, offsets, hashes
    )
    db_bytes = _acl_raw_buffer(header + struct.pack("<4I", chunk_size, 0, clip_hash, 0) + chunk)
    db = Ue45PackageBuilder(legacy_version=-7, ue4_version=522, ue5_version=0, cooked=True)
    cls_db = db.add_import("/Script/ACLPlugin", "Class", "AnimationCompressionLibraryDatabase")
    db_body = db.prop_array("CookedCompressedBytes", "ByteProperty", len(db_bytes), db_bytes)
    db_body += db.fname("None") + struct.pack("<ii", 0, 1) + _inline_bulk_data(b"")
    db.add_export(cls_db, db_path.stem, db_body)
    db_path.write_bytes(db.build())
    anim_path.write_bytes(_wrap_anim_uasset(acl_blob, "SynthAclDbAnim", database_name=db_path.stem))
    return anim_path, db_path


# ---------------------------------------------------------------------------
# Fixture C: Nanite-only fallback-less UE5 StaticMesh
# ---------------------------------------------------------------------------


def write_fixture_nanite_only(out_dir: Path) -> Path:
    """Generate `synth_nanite_only.uasset` (cooked UE5 StaticMesh with no fallback LOD)."""
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    path = out_dir / "synth_nanite_only.uasset"

    b = Ue45PackageBuilder(legacy_version=-8, ue4_version=522, ue5_version=1008, cooked=True)
    cls_sm = b.add_import("/Script/Engine", "Class", "StaticMesh")
    body = bytearray()
    body += b.fname("None") + struct.pack("<i", 0)  # Props=None, skip_object_guid=0
    body += struct.pack("<H", 1)  # FStripDataFlags: editor source data stripped
    body += struct.pack("<i", 1)  # bCooked=1
    body += struct.pack("<ii", 0, 0)  # BodySetup, NavCollision
    body += b"\x00" * 16  # LightingGuid
    body += struct.pack("<i", 0)  # Sockets=0

    body += struct.pack("<iB", 0, 0)  # LODResources count, NumInlinedLODs

    # UE5.1 root page with one leaf cluster, following the Rust UE5.1 Nanite test.
    root_page = bytearray(struct.pack("<4H", 1, 0, 0, 0))  # FFixupChunk
    disk_header = len(root_page)
    root_page += struct.pack("<8I", 0, 1, 0, 1, 0, 0, 0, 0)  # FPageDiskHeader
    cluster_disk_header = len(root_page)
    root_page += bytes(32)  # FClusterDiskHeader, patched below
    gpu_header = len(root_page)
    root_page += struct.pack("<4I", 1, 0, 0, 0)  # FPageGPUHeader
    cluster = len(root_page)
    root_page += bytes(7 * 16)  # FPackedCluster rows

    decode_info_offset = len(root_page) - gpu_header
    root_page += struct.pack("<8I", 0, 0, 100, 100, 0, 0, 0, 0)  # FUVRange_Old
    strip_offset = len(root_page) - disk_header
    root_page += struct.pack("<I", 1) + bytes(44)  # Start triangle [0, 1, 2]
    index_offset = len(root_page) - disk_header
    root_page += struct.pack("<I", 0)
    vertex_ref_mask_offset = len(root_page) - disk_header
    root_page += bytes(32)  # No referenced vertices
    position_offset = len(root_page) - disk_header
    root_page += bytes([0, 0, 0, 100, 0, 0, 0, 100, 0])  # 8 bits per axis
    attribute_offset = len(root_page) - disk_header
    for u, v in ((0, 0), (1, 0), (0, 1)):
        bits = 255 | (255 << 9) | (u << 18) | (v << 26)  # Normal (2x9 bits), UV (2x8 bits)
        root_page += bits.to_bytes(5, "little")

    struct.pack_into("<2I", root_page, disk_header + 24, strip_offset, vertex_ref_mask_offset)
    struct.pack_into(
        "<5I", root_page, cluster_disk_header,
        index_offset, vertex_ref_mask_offset, position_offset, position_offset, attribute_offset,
    )
    struct.pack_into("<2I", root_page, cluster, 3, 1)  # NumVerts, NumTris
    position_bits = 5 | (8 << 4) | (8 << 9) | (8 << 14) | (8 << 19)
    struct.pack_into("<I", root_page, cluster + 16 + 12, position_bits)
    struct.pack_into("<e", root_page, cluster + 3 * 16 + 14, -1.0)  # Leaf EdgeLength
    struct.pack_into("<3I", root_page, cluster + 5 * 16, 34 << 22, decode_info_offset | (1 << 22), 0x88)

    body += struct.pack("<HI", 0, 1)  # Nanite strip flags, ResourceFlags
    body += _inline_bulk_data(b"", flags=1 << 5)  # Unused StreamablePages
    body += struct.pack("<i", len(root_page)) + root_page  # RootData
    body += struct.pack("<i6I", 1, 0, len(root_page), len(root_page), 0, 0, 0)  # PageStreamingStates
    body += struct.pack("<4i", 0, 0, 0, 0)  # HierarchyNodes, HierarchyRootOffsets, PageDependencies, ImposterAtlas
    body += struct.pack("<iiIIHHI", 1, 0, 1, 3, 1, 1, 1)  # Root pages, position precision, input counts, clusters

    b.add_export(cls_sm, "SynthNaniteMesh", bytes(body))
    path.write_bytes(b.build())
    return path


# ---------------------------------------------------------------------------
# Fixture D: Uncooked TextureSource (`TSF_*`), Texture2DArray, TextureCube
# ---------------------------------------------------------------------------


def _float_to_f16_bytes(val: float) -> bytes:
    return struct.pack("<e", val)


def _build_texture_source_package(
    builder: Ue45PackageBuilder, cls_ref: int, name: str, props: bytes, pixels: bytes
) -> bytes:
    # UE5.1 FEditorBulkData with a local payload addressed by absolute file offset.
    body = props + struct.pack("<iH", 0, 0)  # Object GUID absent, UTexture strip flags
    body += struct.pack("<I16s20sq", 0x40, b"", b"", len(pixels))  # Flags, bulk GUID, payload ID, size
    tail_format = "<qHi"  # OffsetInFile, subclass strip flags, bCooked
    body += struct.pack(tail_format, 0, 0, 0)
    builder.add_export(cls_ref, name, body)

    package = bytearray(builder.build())
    payload_offset = len(package)
    struct.pack_into("<q", package, payload_offset - struct.calcsize(tail_format), payload_offset)
    # FCompressedBuffer uses a big-endian 64-byte header. Method 0 stores raw bytes.
    package += struct.pack(">4I2Q32s", 0xB7756362, 0, 0, 1, len(pixels), 64 + len(pixels), b"")
    package += pixels
    return bytes(package)


def write_fixture_uncooked_textures(out_dir: Path) -> dict[str, Path]:
    """Generate uncooked UE5 TextureSource variants, Texture2DArray, and TextureCube."""
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    specs: list[tuple[str, str, str, int, int, int, bytes]] = [
        (
            "synth_tsf_g16",
            "Texture2D",
            "ETextureSourceFormat::TSF_G16",
            2,
            2,
            1,
            struct.pack("<4H", 0, 16384, 32768, 65535),
        ),
        (
            "synth_tsf_rgba16",
            "Texture2D",
            "ETextureSourceFormat::TSF_RGBA16",
            2,
            1,
            1,
            struct.pack("<8H", 65535, 0, 0, 65535, 0, 65535, 0, 65535),
        ),
        (
            "synth_tsf_rgba16f",
            "Texture2D",
            "ETextureSourceFormat::TSF_RGBA16F",
            2,
            1,
            1,
            b"".join(_float_to_f16_bytes(v) for v in (1.0, 0.25, 0.0, 1.0, 0.0, 0.8, 0.4, 1.0)),
        ),
        (
            "synth_tsf_rgba32f",
            "Texture2D",
            "ETextureSourceFormat::TSF_RGBA32F",
            2,
            1,
            1,
            struct.pack("<8f", 1.0, 0.5, 0.0, 1.0, 0.2, 0.9, 0.4, 1.0),
        ),
        (
            "synth_tsf_bgre8",
            "Texture2D",
            "ETextureSourceFormat::TSF_BGRE8",
            2,
            1,
            1,
            bytes([0, 0, 200, 128, 0, 200, 0, 128]),
        ),
        (
            "synth_tsf_rgba8",
            "Texture2D",
            "ETextureSourceFormat::TSF_RGBA8",
            2,
            1,
            1,
            bytes([255, 0, 0, 255, 0, 255, 0, 255]),
        ),
        (
            "synth_tex_array",
            "Texture2DArray",
            "ETextureSourceFormat::TSF_BGRA8",
            2,
            2,
            2,
            bytes([0, 0, 255, 255] * 4 + [255, 0, 0, 255] * 4),
        ),
        (
            "synth_tex_cube",
            "TextureCube",
            "ETextureSourceFormat::TSF_BGRA8",
            2,
            2,
            6,
            b"".join(
                bytes([b_c, g_c, r_c, 255] * 4)
                for r_c, g_c, b_c in (
                    (255, 0, 0),
                    (0, 255, 0),
                    (0, 0, 255),
                    (255, 255, 0),
                    (255, 0, 255),
                    (0, 255, 255),
                )
            ),
        ),
    ]

    out: dict[str, Path] = {}
    for slug, cls_name, fmt, w, h, slices, raw_pixels in specs:
        b = Ue45PackageBuilder(legacy_version=-8, ue4_version=522, ue5_version=1008, cooked=False)
        cls_ref = b.add_import("/Script/Engine", "Class", cls_name)
        src_props = (
            b.prop_int("SizeX", w)
            + b.prop_int("SizeY", h)
            + b.prop_int("NumSlices", slices)
            + b.prop_enum("Format", "ETextureSourceFormat", fmt)
            + b.prop_bool("bPNGCompressed", False)
            + b.fname("None")
        )
        props = b.prop_struct("Source", "TextureSource", src_props) + b.fname("None")
        p = out_dir / f"{slug}.uasset"
        p.write_bytes(_build_texture_source_package(b, cls_ref, slug, props, raw_pixels))
        out[slug] = p
    return out


# ---------------------------------------------------------------------------
# Fixture E: UE5 USoundWave streamed chunks & codecs
# ---------------------------------------------------------------------------


def _make_adpcm_payload(samples: int = 256) -> bytes:
    # Minimal IMA ADPCM block: 4-byte header (predictor i16, step_index u8, pad u8) + nibbles
    return struct.pack("<hBB", 0, 10, 0) + (b"\x12\x34" * (samples // 4))


def write_fixture_ue5_soundwaves(out_dir: Path) -> dict[str, Path]:
    """Generate UE5 `USoundWave` streamed assets (`BINKA`, `RADA`, `OPUS`, `ADPCM`)."""
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    opus_packet = b"\xf8\xff\xfe"  # Mono Opus silence, one 20 ms frame
    opus_payload = (
        b"UEOPUS\x00\x00"
        # Version, channels, source/encoded rates, active samples, frames, and three timing fields.
        + struct.pack("<BBIIQIiii", 0, 1, 48000, 48000, 960, 1, 0, 0, 0)
        + struct.pack("<H", len(opus_packet))
        + opus_packet
    )
    codec_payloads: dict[str, tuple[str, bytes]] = {
        "binka": ("BINKA", b"BINKA\x01\x00\x00" + struct.pack("<II", 48000, 1) + b"\x00" * 128),
        "rada": ("RADA", b"RADA\x01\x00\x00\x00" + struct.pack("<II", 48000, 1) + b"\x00" * 128),
        "opus": ("OPUS", opus_payload),
        "adpcm": ("ADPCM", _make_adpcm_payload()),
    }

    out: dict[str, Path] = {}
    for slug, (fmt_name, payload) in codec_payloads.items():
        b = Ue45PackageBuilder(legacy_version=-8, ue4_version=522, ue5_version=1008, cooked=True)
        cls_sw = b.add_import("/Script/Engine", "Class", "SoundWave")
        props = (
            b.prop_int("SampleRate", 48000)
            + b.prop_int("NumChannels", 1)
            + b.prop_bool("bStreaming", True)
            + b.fname("None")
        )
        body = bytearray()
        body += props
        body += struct.pack("<i", 0)  # skip_object_guid
        body += struct.pack("<i", 1)  # bCooked=1
        body += b"\x11" * 16  # CompressedDataGuid
        body += struct.pack("<i", 1)  # NumChunks = 1
        body += b.fname(fmt_name)  # StreamedFormat
        body += struct.pack("<i", 1)  # chunk bCooked = 1
        body += _inline_bulk_data(payload)
        body += struct.pack("<ii", len(payload), len(payload))  # DataSize, AudioDataSize
        b.add_export(cls_sw, f"SynthSound_{slug.upper()}", bytes(body))
        p = out_dir / f"synth_ue5_sound_{slug}.uasset"
        p.write_bytes(b.build())
        out[slug] = p
    return out


# ---------------------------------------------------------------------------
# Fixture F: Dreamcast PVRT YUV422 (rect + twiddled) & PAL4 / PAL8
# ---------------------------------------------------------------------------


def _pvr_header(pixel_fmt: int, data_fmt: int, w: int, h: int, payload_len: int) -> bytes:
    return (
        b"PVRT"
        + struct.pack("<IBBHHH", 8 + payload_len, pixel_fmt, data_fmt, 0, w, h)
    )


def write_fixture_pvrt(out_dir: Path) -> dict[str, Path]:
    """Generate Dreamcast PVRT fixtures for YUV422, PAL4, and PAL8."""
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    out: dict[str, Path] = {}

    # 1. YUV422 Rectangle (4x2, 16 bytes UYVY)
    yuv_payload = bytes([128, 235, 128, 235] * 4)
    p_rect = out_dir / "synth_pvrt_yuv422_rect.pvr"
    p_rect.write_bytes(_pvr_header(0x03, 0x09, 4, 2, len(yuv_payload)) + yuv_payload)
    out["yuv422_rect"] = p_rect

    # 2. YUV422 Twiddled (4x4, 32 bytes UYVY)
    yuv_twid_payload = bytes([128, 200, 128, 220] * 8)
    p_twid = out_dir / "synth_pvrt_yuv422_twiddled.pvr"
    p_twid.write_bytes(_pvr_header(0x03, 0x01, 4, 4, len(yuv_twid_payload)) + yuv_twid_payload)
    out["yuv422_twiddled"] = p_twid

    # 3. PAL4 (4x4, 16-entry palette ARGB1555 + 8B packed nibbles)
    pal4_table = b"".join(struct.pack("<H", 0x8000 | ((i * 2) << 10) | (i << 5) | i) for i in range(16))
    pal4_pixels = bytes([0x10, 0x32, 0x54, 0x76, 0x98, 0xBA, 0xDC, 0xFE])
    pal4_payload = pal4_table + pal4_pixels
    p_pal4 = out_dir / "synth_pvrt_pal4.pvr"
    p_pal4.write_bytes(_pvr_header(0x00, 0x05, 4, 4, len(pal4_payload)) + pal4_payload)
    out["pal4"] = p_pal4

    # 4. PAL8 (4x4, 256-entry palette ARGB1555 + 16B indices)
    pal8_table = b"".join(struct.pack("<H", 0x8000 | ((i & 31) << 10) | ((i & 31) << 5) | (i & 31)) for i in range(256))
    pal8_pixels = bytes(range(16))
    pal8_payload = pal8_table + pal8_pixels
    p_pal8 = out_dir / "synth_pvrt_pal8.pvr"
    p_pal8.write_bytes(_pvr_header(0x00, 0x07, 4, 4, len(pal8_payload)) + pal8_payload)
    out["pal8"] = p_pal8

    return out


# ---------------------------------------------------------------------------
# Fixture G: Negative / Malformed boundary fixtures
# ---------------------------------------------------------------------------


def write_fixture_negative(out_dir: Path) -> dict[str, Path]:
    """Generate deterministic malformed / boundary negative fixtures."""
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    out: dict[str, Path] = {}

    # 1. Truncated .utoc
    p_trunc_utoc = out_dir / "neg_truncated.utoc"
    p_trunc_utoc.write_bytes(b"-==--==--==--==-" + b"\x00" * 48)
    out["truncated_utoc"] = p_trunc_utoc

    # 2. Overflowing ACL header (num_tracks = 0xFFFFFFFF)
    acl_bad = bytearray(_build_acl_header_blob())
    struct.pack_into("<II", acl_bad, 16, 0xFFFFFFFF, 0xFFFFFFFF)
    p_bad_acl = out_dir / "neg_acl_overflow.uasset"
    p_bad_acl.write_bytes(_wrap_anim_uasset(bytes(acl_bad), "NegAclOverflow"))
    out["acl_overflow"] = p_bad_acl

    # 3. Truncated PVRT
    p_trunc_pvr = out_dir / "neg_truncated_pvrt.pvr"
    p_trunc_pvr.write_bytes(_pvr_header(0x00, 0x01, 4, 4, 32) + b"\x01\x02\x03\x04")
    out["truncated_pvrt"] = p_trunc_pvr

    # 4. Overflowing XPR1
    p_bad_xpr = out_dir / "neg_overflow_xpr1.xpr"
    p_bad_xpr.write_bytes(b"XPR1" + struct.pack("<III", 0xFFFFFFFF, 0xFFFFFFFF, 0xFFFFFFFF))
    out["overflow_xpr1"] = p_bad_xpr

    # 5. Negative/overflow FByteBulkData inside Texture2D
    b = Ue45PackageBuilder(legacy_version=-8, ue4_version=522, ue5_version=1008, cooked=False)
    cls_tex = b.add_import("/Script/Engine", "Class", "Texture2D")
    props = (
        b.prop_struct(
            "Source",
            "TextureSource",
            b.prop_int("SizeX", 2)
            + b.prop_int("SizeY", 2)
            + b.prop_int("NumSlices", 1)
            + b.prop_enum("Format", "ETextureSourceFormat", "TSF_BGRA8")
            + b.prop_bool("bPNGCompressed", False)
            + b.fname("None"),
        )
        + b.fname("None")
    )
    bad_bulk = struct.pack("<IiIq", 0x40, -5, 0x7FFFFFFF, 0)
    b.add_export(cls_tex, "NegBulkTex", props + struct.pack("<iH", 0, 0) + bad_bulk + struct.pack("<Hi", 0, 0))
    p_bad_bulk = out_dir / "neg_overflow_bulk.uasset"
    p_bad_bulk.write_bytes(b.build())
    out["overflow_bulk"] = p_bad_bulk

    # 6. Corrupt .ukx package
    p_corrupt_ukx = out_dir / "neg_corrupt_pkg.ukx"
    p_corrupt_ukx.write_bytes(struct.pack("<IHHHH", PACKAGE_FILE_TAG, 128, 29, 0xFFFF, 0xFFFF) + b"\xff" * 24)
    out["corrupt_ukx"] = p_corrupt_ukx

    # 7. Zero-byte .uasset
    p_empty = out_dir / "neg_empty.uasset"
    p_empty.write_bytes(b"")
    out["empty_uasset"] = p_empty

    return out


def generate_all_fixtures(out_dir: Path) -> dict[str, object]:
    """Generate all deterministic synthetic fixtures A–G into `out_dir`."""
    out_dir = Path(out_dir)
    return {
        "iostore_ctr_indexed": write_fixture_iostore_aes_ctr(out_dir / "iostore", indexed=True),
        "iostore_ctr_unindexed": write_fixture_iostore_aes_ctr(out_dir / "iostore", indexed=False),
        "acl_stripped": write_fixture_acl_stripped(out_dir / "acl"),
        "acl_database": write_fixture_acl_database(out_dir / "acl"),
        "acl_skel_mesh": write_fixture_skel_mesh(out_dir / "acl"),
        "nanite_only": write_fixture_nanite_only(out_dir / "nanite"),
        "uncooked_textures": write_fixture_uncooked_textures(out_dir / "textures"),
        "ue5_soundwaves": write_fixture_ue5_soundwaves(out_dir / "sounds"),
        "pvrt": write_fixture_pvrt(out_dir / "pvrt"),
        "negative": write_fixture_negative(out_dir / "negative"),
    }
