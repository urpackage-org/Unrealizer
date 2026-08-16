# Package Version Ranges

Maps package version numbers to engine generations and specific games.

## UE1 (versions 60-69)

| Version | Games |
|---------|-------|
| 61 | Unreal (original 1998) |
| 63 | Unreal beta patches |
| 64 | Unreal Tournament (1999) |
| 66 | Deus Ex (2000) |
| 68 | Rune, Wheel of Time |
| 69 | Undying, Harry Potter 1-2 |

## UE2 (versions 100-128)

| Version | Games |
|---------|-------|
| 100-110 | Early UE2 licensees |
| 119 | UT2003 |
| 123 | Lineage 2, Republic Commando |
| 126 | UT2004 |
| 128 | Splinter Cell, America's Army |

## UE3 (versions 241-867+)

Extremely wide range. Licensee version is critical for disambiguation.

| Version Range | Games |
|--------------|-------|
| 241-300 | Early UE3 (Gears of War 1) |
| 300-400 | Mass Effect 1, Bioshock |
| 400-500 | Mass Effect 2, Batman Arkham Asylum |
| 500-600 | Borderlands, XCOM |
| 600-700 | Mass Effect 3, Batman Arkham City |
| 700-800 | Dishonored, Bioshock Infinite |
| 800-867+ | Rocket League, late UE3 titles |

## UE4 (custom versioning)

UE4 uses a different versioning scheme: engine version (4.0-4.27) combined with per-game custom version GUIDs. Package version field is less meaningful; the custom version system in the header determines format.

## UE5 (continues UE4 scheme)

Extends UE4 versioning. Key additions tracked via custom version GUIDs for Nanite, Lumen, World Partition, Large World Coordinates, etc.
