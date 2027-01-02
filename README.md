<img src="https://raw.githubusercontent.com/kuiperbelt-dev/cad-studio-cosmic/main/docs/images/dev.kuiperbelt.CadStudio.svg" alt="" width="96" align="right">

# CAD Studio

Makes 3D-printable parts from a description. Your AI agent (Claude Code, Codex or Gemini CLI) models the part, and you adjust it with sliders and send it to your slicer.

[Manual](https://github.com/kuiperbelt-dev/cad-studio-cosmic/blob/main/docs/MANUAL.md) · [kuiperbelt.dev/cad-studio](https://kuiperbelt.dev/cad-studio/) · [What's new](https://github.com/kuiperbelt-dev/cad-studio-cosmic/blob/main/CHANGELOG.md)

![CAD Studio with a holder for a breadboard and an ESP32 board in the 3D view, the chat that shaped it on the left, sliders for its dimensions, and its drawing on the right](https://raw.githubusercontent.com/kuiperbelt-dev/cad-studio-cosmic/main/docs/images/project.png)

The agent is one you already have: Claude Code, Codex, or another that speaks the Agent Client Protocol, such as Gemini CLI. It writes a [build123d](https://build123d.readthedocs.io) script, and CAD Studio runs it and shows you the part. Moving a slider rebuilds the part without asking the agent again. When it's right, open it in your slicer.

This is a Rust port of [cad-studio](https://github.com/filippofinke/cad-studio) for macOS by Filippo Finke. Projects open in either one.

## Install

For Pop!_OS, Ubuntu 24.04 or newer, and Fedora 44 and 45, on 64-bit Intel and AMD processors. CAD Studio is made for COSMIC, and needs a graphics driver with Vulkan or OpenGL.

On Pop!_OS, Ubuntu and Debian, add my package source once, and you get updates with the rest of your system:

```sh
wget https://apt.kuiperbelt.dev/kuiperbelt-archive.deb
sudo apt install ./kuiperbelt-archive.deb
sudo apt update
sudo apt install cad-studio-cosmic
```

After that all my apps are in COSMIC Store too.

On Fedora:

```sh
sudo curl -Lo /etc/yum.repos.d/kuiperbelt.repo \
  https://dnf.kuiperbelt.dev/kuiperbelt.repo
sudo dnf install cad-studio-cosmic
```

To install without the package source, download the `.deb` from the [releases page](https://github.com/kuiperbelt-dev/cad-studio-cosmic/releases), open a terminal in that folder and run `sudo apt install ./cad-studio-cosmic_*_amd64.deb`. The Fedora `.rpm` is on the same page.

There is also an AppImage, a Flatpak and a `.tar.gz` on the same page. [About the Flatpak](https://github.com/kuiperbelt-dev/cad-studio-cosmic/blob/main/docs/MANUAL.md#flatpak): it is not a sandbox, because it starts your agent on the computer itself.

## First steps

First install an AI agent and sign in to it. That is done in a terminal, and the manual has [the commands](https://github.com/kuiperbelt-dev/cad-studio-cosmic/blob/main/docs/MANUAL.md#the-agent). What you type and attach goes to the agent's maker, and counts against your plan there.

1. Open CAD Studio, choose your kind of printer and click **Continue**.
2. Click **Install** when it offers to set up Python. That's a download of about 340 MB, and 1.1 GB on disk.
3. Click **Create New Project…** and give it a name and a folder.
4. Type what you want, for example "a 40 × 40 × 3 mm L bracket with two M4 holes", and press Enter.

Ctrl+? lists the keys.

## Known limits

- With Claude Code, the agent runs commands on your computer as you, without asking first. You can [restrict that](https://github.com/kuiperbelt-dev/cad-studio-cosmic/blob/main/docs/MANUAL.md#what-the-agent-can-do-on-your-computer).
- Only open projects from people you trust. A project is a program, and it runs when you build it.
- How good a part gets depends on the agent and its model. Check the dimensions before you print.
- STL and 3MF files are always in millimeters.
- The app is in English, German, French and Italian. No packages for ARM.

## Privacy and files

CAD Studio doesn't collect anything, and has no account or server of its own. Your agent talks to its maker's service. Setting up Python downloads from PyPI, and two of the agent adapters come from npm. [What is sent to the agent](https://github.com/kuiperbelt-dev/cad-studio-cosmic/blob/main/docs/MANUAL.md#what-is-sent).

| Where | What |
|---|---|
| Your project folder | The script, the models and drawings, and in `.cadstudio/` the chat and earlier versions |
| `~/.config/cad-studio/settings.json` | Settings |
| `~/.local/share/cad-studio/` | The Python environment |
| `~/.cache/cad-studio/` | Cached drawings |
| `~/.config/cosmic/dev.kuiperbelt.CadStudio/` | Recent projects and the window's layout |

The Flatpak keeps its settings, Python environment and cache under `~/.var/app/dev.kuiperbelt.CadStudio/`.

## Build it yourself

You need a current stable [Rust](https://rustup.rs) and these packages:

```sh
sudo apt install build-essential just pkg-config cmake libxkbcommon-dev \
  libwayland-dev libvulkan-dev libfontconfig-dev libfreetype-dev libssl-dev \
  libinput-dev libudev-dev libseat-dev libgbm-dev libegl-dev
git clone https://github.com/kuiperbelt-dev/cad-studio-cosmic
cd cad-studio-cosmic
just install
```

This installs into `~/.local`; `just uninstall` removes it again.

## Feedback and contributing

My apps don't phone home, so I only know what you tell me. What broke, what's missing, what gets on your nerves? [Send feedback](https://kuiperbelt.dev/feedback/) or open an [issue](https://github.com/kuiperbelt-dev/cad-studio-cosmic/issues). Tell me if you like something, too.

If you like to tinker, it's all here. Take CAD Studio apart, build your own version, send me a pull request. [docs/architecture.md](https://github.com/kuiperbelt-dev/cad-studio-cosmic/blob/main/docs/architecture.md) explains how it works inside.

## License

[MIT](https://github.com/kuiperbelt-dev/cad-studio-cosmic/blob/main/LICENSE), with Filippo Finke's copyright for the original cad-studio and mine for the port. [THIRD-PARTY-LICENSES.md](https://github.com/kuiperbelt-dev/cad-studio-cosmic/blob/main/THIRD-PARTY-LICENSES.md) lists everything built into it.

COSMIC is a trademark of System76, Inc. CAD Studio is an independent project and is not affiliated with or endorsed by System76, Anthropic, OpenAI or Google.

This project was written with substantial help from AI coding tools, and reviewed and tested by a human.
