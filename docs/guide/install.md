# Install Unrealizer

Unrealizer is two programs:

- **unrealizer-viewer**, the window with the 3D view, builders and editors. Most of this guide uses it.
- **unrealizer**, the command line tool. It does the same conversions from a terminal, which helps when you want to convert hundreds of files or run a script. See [Command line](command-line.md).

Both come in every download. You also need at least one Unreal game installed (Steam, GOG or disc all work).

## Windows

1. Open the [latest release](https://github.com/urpackage-org/Unrealizer/releases/latest).
2. Under **Assets**, download `unrealizer-0.3.36-windows-x86_64-setup.exe`.
3. Run it. It installs for your user only, so Windows doesn't ask for an administrator password. If Windows SmartScreen warns that the app is unrecognised, click **More info**, then **Run anyway**.
4. The installer offers two options: **Add the unrealizer command to PATH** (leave it ticked, so `unrealizer` works in a terminal) and **Create a desktop shortcut for the viewer**.
5. Start **Unrealizer Viewer** from the Start menu.

To remove it, use **Uninstall Unrealizer** in the Start menu folder, or Windows Settings > Apps.

Prefer no installer? Download `unrealizer-0.3.36-windows-x86_64.zip` instead, unzip it anywhere and double-click `unrealizer-viewer.exe`.

## Linux

1. Download `unrealizer-0.3.36-linux-x86_64.tar.gz` from the [latest release](https://github.com/urpackage-org/Unrealizer/releases/latest).
2. Unpack it and run the installer from a terminal:

   ```sh
   tar xzf unrealizer-0.3.36-linux-x86_64.tar.gz
   cd unrealizer-0.3.36-linux-x86_64
   ./install.sh
   ```

3. Start **Unrealizer** from your application menu, or type `unrealizer-viewer` in a terminal.

`install.sh` copies both programs to `~/.local/bin` and adds a menu entry. It doesn't need root. If it says `~/.local/bin` is not on your PATH, add this line to `~/.bashrc` (or your shell's startup file) and open a new terminal:

```sh
export PATH="$HOME/.local/bin:$PATH"
```

To remove it: `./install.sh --uninstall`.

To install for every user: `PREFIX=/usr/local sudo -E ./install.sh`. To remove that install: `PREFIX=/usr/local sudo -E ./install.sh --uninstall`.

The Linux build runs on any distribution with glibc 2.35 or newer (Ubuntu 22.04, Debian 12, Fedora 36, Arch, CachyOS and later).

## Check that it works

Open a terminal (on Windows, PowerShell) and type:

```
unrealizer --version
```

It should print `unrealizer 0.3.36`. Then:

```
unrealizer games
```

lists the Unreal games Unrealizer found in your Steam libraries. If your game is from a disc or GOG, it won't be listed yet; that's fine. You can add its folder later.

## Updates

The viewer checks GitHub for a newer release when you choose **Help > Check for Updates**, or on every start if you tick **Help > Check for updates on startup**. When one is out, an **⬆ Update** button appears at the right of the menu bar and opens the download page. Install the new version over the old one; your settings stay.

## Building from source

You only need this to change the code. See [For contributors](contributing.md#build-from-source).

## Graphics requirements

The viewer draws with your graphics card through Vulkan, DirectX 12, Metal or OpenGL. Any card from the last ten years works. If the window doesn't open or goes black, see [Troubleshooting](troubleshooting.md#the-viewer-window-wont-open-or-goes-black).

Next: [Unreal files explained](basics.md).
