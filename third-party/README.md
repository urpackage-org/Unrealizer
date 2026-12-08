# Third-party notices

License notices for code that Unrealizer adapts from other projects. Release
builds copy them into `THIRD-PARTY-LICENSES.txt`
(`scripts/third_party_licenses.py`). See [CREDITS.md](../CREDITS.md).

- `UEViewer-LICENSE.txt`: UE Viewer (UModel), Konstantin Nosov. Mesh,
  animation, texture and Xbox 360 untiling code follows its readers.
- `ACL-LICENSE.txt`: Animation Compression Library, Nicholas Frechette. The
  inline ACL decoder in `crates/unrealizer-core/src/assets/ue45/acl.rs`
  follows its stream layout and bit-rate tables.

The vendored `lzxd` license sits with its code in
`crates/unrealizer-core/src/compression/lzxd/LICENSE-MIT`.
