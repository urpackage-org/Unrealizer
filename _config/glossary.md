# Glossary

UE-specific terminology used throughout the project.

| Term | Definition |
|------|-----------|
| Package | Binary container file holding one or more serialized UObjects |
| UObject | Base class for all serialized objects in Unreal Engine |
| Export | An object defined in this package (serialized data lives here) |
| Import | A reference to an object defined in another package |
| Name Table | Array of unique strings referenced by index throughout the package |
| FName | An indexed reference into the name table (compact int in UE1-3, int32+int32 in UE4/5) |
| FString | Length-prefixed string (ASCII in UE1, may be UTF-16 in UE3+) |
| Compact Index | Variable-length integer encoding (1-5 bytes) used in UE1-3 |
| FGuid | 128-bit globally unique identifier (4 x uint32) |
| Property Tag | Self-describing serialized property: name + type + size + value, terminated by "None" |
| Package Version | uint16 at offset 0x04 that determines the binary layout of the rest of the header |
| Licensee Version | uint16 at offset 0x06 for game-specific format variations |
| Cooked Package | Pre-processed package optimized for a specific platform (UE3+) |
| PAK | Archive format containing multiple .uasset/.uexp pairs (UE4/5) |
| IoStore | UE5 archive format (.ucas container + .utoc table of contents) for fast loading |
| Nanite | UE5 virtualized micropolygon mesh representation |
| Lumen | UE5 global illumination system |
| Substrate | UE5 layered material system (formerly Strata) |
| Cascade | UE3/4 particle system (deprecated in UE5 in favor of Niagara) |
| Niagara | UE4/5 GPU-compute particle system |
| ACL | Animation Compression Library used in UE4/5 |
| BSP | Binary Space Partitioning - UE1/2 level geometry |
| Karma | UE2 physics engine |
| PhysX | UE3/4 physics engine (NVIDIA) |
| Chaos | UE5 physics engine (Epic's replacement for PhysX) |
| Character closure | Mesh + skeleton + skin weights + animation sequences + material slots + skin textures required to render one character. Optional audio. Not UnrealScript/Blueprint pawn logic. |
| EPolyFlags | UE1/UE2 surface bits on a mesh material slot (`PF_Masked` 0x02, `PF_Translucent` 0x04, `PF_Modulated` 0x40, `PF_TwoSided` 0x100, `PF_AlphaBlend` 0x20000). Mapped to PBR blend mode in Phase B. |

> **Canon review note (2026-11-29):** FName is a compact index only in UE1-2; UE3 (and UE4/5) store FName as i32 index + i32 number. The uint16 version/licensee at 0x04/0x06 applies to UE1-3 only; UE4/5 have an i32 LegacyFileVersion there, and UE2 FStrings can also be UTF-16 (negative length), as UT2004 WarfareFonts.utx shows.
