# UnrealScript editor

> **In testing.** This works on the files we've tried, but it hasn't been confirmed perfect. Check the results before you rely on them, and please [report problems](https://github.com/urpackage-org/Unrealizer/issues).

UnrealScript is the programming language of UT99, UT2004, Unreal Championship 2 and UT3. Almost every mod (mutators, new weapons, game types) is written in it. The **📜 UnrealScript** workspace lets you read the game's own code, start a mod from a template that compiles first time, and build it with the game's own compiler. It is aimed at people who have never written a mod.

Switch to it with **📜 UnrealScript** in the menu bar or **Ctrl+2**. **👁 Viewer** or **Ctrl+1** goes back.

![The UnrealScript workspace](img/23-unrealscript.png)

## A few terms

- **Class**: one `.uc` text file, one piece of behaviour. `class MyMutator extends Mutator;` makes a new class based on the stock `Mutator`.
- **extends / parent class**: your class starts as a copy of its parent and changes only what you write. Most mods are a handful of small classes extending stock ones.
- **Package**: a folder of classes that compiles into one `.u` file, for example `MyMod/Classes/*.uc` → `System/MyMod.u`.
- **Mutator**: the simplest kind of mod. It changes a rule of the game (low gravity, only rocket launchers) and players switch it on from the game's Mutators menu.
- **Compile**: turn the `.uc` text into the `.u` package the game loads. The game ships its own compiler: `ucc make` for UT99 and UT2004, `UT3.com make` for UT3.

## Make your first mod, step by step

1. **Pick your game** in the drop-down at the top left (for example **Unreal Tournament 2004**). It lists the UT99, UT2004 and UT3 installs Unrealizer found. This sets the language dialect, where your mod goes and which compiler runs.
2. Press **📚 Load stock classes**. It reads the source of every class the game ships, so you can browse them and the editor knows every stock name.
3. Press **✨ New mod…**. Answer **What do you want to make?** (Mutator, Weapon, Character or Game type; each shows a one-line description), check the **Game**, then give the **Package** (your mod's name, which becomes `<Package>.u`) and the **Class name**. Use letters, digits and `_` only. **Files:** shows where it will be written. Press **Create**.

   ![The New mod dialog](img/24-new-mod.png)

   The template writes every file the mod needs, including the registration files the game reads to list it (`.int` for UT2004 and UT99, `.upl` for characters, `.ini` for UT3). A weapon template includes the gun, its fire mode, a pickup and a mutator that puts it in the arena. Existing files are never overwritten.
4. Edit the class. Click on any word and the **💡 Helper** explains it.
5. Press **▶ Compile**. It saves your files and runs the game's compiler. The first time, it offers to register your package in the game's ini file so the compiler will build it (**Register your package**, then **Add it and compile**). A backup of the ini is kept as `.ini.bak`.
6. If there are errors, they appear in **Problems** at the bottom. Click one to jump to its line; the Helper shows **Compiler says**, **What it means** and **How to fix it** in plain words.
7. When it compiles, start the game. A mutator shows in the game's Mutators list.

## The parts of the workspace

| Part | What it does |
|---|---|
| **Classes** (left) | The inheritance tree of every class loaded, or a search (**🔍 Find class**; Esc clears it). Stock classes open read-only (🔒). Right-click a class to open it, **➕ Subclass in my mod**, or copy its name |
| **Tabs** | One per open file. Right-click to close, **Close others** (tabs with unsaved edits stay open) or copy the path. Middle-click closes a tab |
| **Editor** | Syntax highlighting for the game's dialect, line numbers, **Ctrl+S** to save, **Go to line**. **F12** or **Ctrl+click** on a name jumps to where it is defined: a class, or a function or variable looked up through the parent classes |
| **💡 Helper** | Explains the word under the cursor: plain-language notes for about 45 common stock classes and 35 keywords, the class's parent chain, where a member is declared, an outline of the open class, and **Did you mean** suggestions. **➕ Subclass in my mod** starts `class MyX extends X;` |
| **✂ Snippets** | Ready-made code in the right form for your game: loop over players or actors, timers, replication, states, logging, casts |
| **▶ Compile** | Saves and runs the game's compiler (see above) |
| **Problems** | Compiler errors with plain-language fixes. Right-click to copy |
| **Output** | The compiler's full output (the tab next to **Problems**) |

You can also open a mod directly: `unrealizer-viewer MyMod/Classes/MyMutator.uc`, or a folder holding `<Package>/Classes`. In the viewer's Content Browser, right-click a `.u` or `.uc` file, or a class inside a package, and choose **📜 Open in UnrealScript editor**.

## Where your files go

| Game | Your sources | Compiled package | Registered in |
|---|---|---|---|
| UT99 | `<game>/<Package>/Classes/*.uc` | `System/<Package>.u` | `System/UnrealTournament.ini`, `[Editor.EditorEngine]` |
| UT2004 | `<game>/<Package>/Classes/*.uc` | `System/<Package>.u` | `System/UT2004.ini`, `[Editor.EditorEngine]` |
| UT3 | `Documents/My Games/Unreal Tournament 3/UTGame/Src/<Package>/Classes` | `UTGame/Unpublished/CookedPC/Script/<Package>.u` | `UTGame/Config/UTEditor.ini`, `[ModPackages]` |

With no game picked, new mods go to `~/UnrealizerMods/<Package>`.

## On Linux

The Steam versions ship Windows-only compilers. Unrealizer runs them through `wine`, which must be installed and on your PATH. UT3 compiles with the Proton build and prefix Steam uses for it, and its user folder is looked for in the Proton prefix (`compatdata/13210`) as well as Windows Documents.

## Good to know

- UT3 ships without script source: its `.u` files are compressed and stripped. To browse UT3 classes, open Epic's UT3 script source release as a folder.
- Turning compiled code back into source (decompiling) isn't supported. UT99 and UT2004 keep the source inside their `.u` files, which is what **📚 Load stock classes** reads.
- The outline and go-to-definition read the text without compiling, so they keep working on broken code but can miss unusual declarations (operators, some UE3 macros).

## From the command line

```
unrealizer script extract System/Botpack.u -o src/     # every class as src/Botpack/Classes/*.uc
unrealizer script outline MyMod/Classes/MyMutator.uc   # variables, functions, states with line numbers
unrealizer script explain "Unrecognized type 'Weapn'"  # a compiler error in plain words
```
