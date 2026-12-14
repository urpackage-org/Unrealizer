# Recipes

> **In testing.** This works on the files we've tried, but it hasn't been confirmed perfect. Check the results before you rely on them, and please [report problems](https://github.com/urpackage-org/Unrealizer/issues).

A recipe is a small `.recipe.json` file that says how to build a mixed character or weapon: which game files to load, which character or weapon is the base, and which part comes from where. It holds no models or textures. Anyone who owns the same games can rebuild your mix from it, and you can post it anywhere without sharing the publisher's content.

## Make one

In the [Character Builder](character-builder.md) or [Weapon Builder](weapon-builder.md), open **Presets & Recipes** and press **💾 Save**, or **📋** to copy it to the clipboard. **💾 Export glTF** also writes a `<Name>.recipe.json` next to the model.

## Use one

- In a builder: **Presets & Recipes > 📂 Load**, pick the file. It loads the sources from your installs and builds the mix.
- On the command line:

  ```
  unrealizer mix night-merc.recipe.json -o out/NightMerc
  ```

Recipes name game files like `ut2004:Animations/HumanFemaleA.ukx`. Unrealizer replaces `ut2004:` with your UT2004 folder, found in your Steam libraries. For a disc or GOG install, tell it where the game is:

```
unrealizer mix night-merc.recipe.json -o out/NightMerc --game-dir "D:/Games/UT2004"
```

## Check one before sharing

```
unrealizer recipe check my-mix.recipe.json
```

It lists everything that would stop someone else from using it (a path to your own disk instead of a `game:` path, a game missing from the recipe's game list, a newer format version) and prints `ok` when it's ready.

## Share one

1. Run `recipe check` until it says `ok`.
2. Optionally render a preview with [Photo Mode](photo-mode.md) and name it in the recipe's `meta.preview`.
3. Post the `.recipe.json` (and the preview picture). Don't post the converted glTF or textures.

The project's [GitHub Discussions](https://github.com/urpackage-org/Unrealizer/discussions) is a good place to share mixes.

## Make a gallery page

```
unrealizer recipe gallery my-recipes/ -o my-recipes/index.html
```

writes one HTML page with a card per recipe: title, author, games, tags, what parts it picks, the command to build it, and a download link. It has no scripts, so it works opened from disk or on any static host (GitHub Pages, a mod site). See the [built-in examples gallery](../recipes/examples/index.html).

## The format

A recipe file wraps the mix in a small envelope:

```json
{
  "unrealizer_recipe": 1,
  "kind": "character",
  "meta": {
    "title": "Night Merc",
    "author": "your name",
    "description": "Egypt's head and Night's arms on a Merc body.",
    "games": ["ut2004"],
    "tags": ["female"],
    "license": "CC0-1.0",
    "preview": "night-merc.png"
  },
  "recipe": {
    "name": "NightMerc",
    "base": "merc",
    "parts": [
      { "source": "egypt", "regions": ["head"] },
      { "source": "night", "regions": ["left_arm", "right_arm", "left_hand", "right_hand"] }
    ],
    "sources": {
      "merc":  { "package": "ut2004:Animations/HumanFemaleA.ukx", "asset": "MercFemaleB",  "skins": ["ut2004:Textures/PlayerSkins.utx"] },
      "egypt": { "package": "ut2004:Animations/HumanFemaleA.ukx", "asset": "EgyptFemaleA", "skins": ["ut2004:Textures/PlayerSkins.utx"] },
      "night": { "package": "ut2004:Animations/HumanFemaleA.ukx", "asset": "NightFemaleA", "skins": ["ut2004:Textures/PlayerSkins.utx"] }
    }
  }
}
```

Game ids for paths: `ut99`, `ut2004`, `uc2`, `ut3`, `ut4`, `ue5`. Every field, the weapon form and the versioning rules are in the [recipe format reference](../recipes/README.md). Editors that understand JSON Schema can check files against [recipe-v1.schema.json](../recipes/recipe-v1.schema.json).
