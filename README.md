<p align="center"><img src="logo/cr8-name.png" alt="Cr8, native container engine" height="300"></p>

# Cr8

**Cr8 is a container platform for Linux, Windows and macOS.** Build, run and manage containers with its own engine, its own command line, its own Compose and a native window. Written in Rust, and open source.

- **Fast:** on Linux, a container starts in 38 ms, and the idle engine uses 3 MB of memory.
- **Complete:** images, builds, Compose, hot reload, networks, backups, updates and devices, in one program.
- **Yours:** no account and no paid plans, for people and companies alike.

[Install](#install) · [Features](#features) · [Quick start](#quick-start) · [Performance](#performance) · [Reference](docs/reference.md) · [Contributing](#contributing)

<picture>
  <source srcset="docs/shots/dark.png" media="(prefers-color-scheme: dark)">
  <img src="docs/shots/containers.png" alt="The Cr8 window: containers with their state, ports, processor and memory use, and the log of the selected one">
</picture>

## Features

### Develop

- **[Hot reload](docs/reference.md#hot-reload):** save a file, and Cr8 builds and swaps in the new version in the background. The page in your browser reloads too. If a build fails, the old version keeps running.
- **[GitHub](docs/reference.md#your-github-repositories):** connect your account, then clone, build and start a repository with one click.
- **[No Dockerfile needed](docs/reference.md#without-a-dockerfile):** Cr8 recognizes Node.js, Python, Go, Rust, PHP, Java and web pages, writes the files, and starts the database beside them.
- **[A shell for every container](docs/reference.md#a-shell-for-every-container):** also for images that have none.
- **Startup times:** `cr8 why NAME` shows where the time goes when a container starts slowly.
- **Project logs:** read all containers of a project as one log, in order, and search or clear it.

### Connect

- **[Names in the browser](docs/reference.md#names-in-the-browser):** `http://web.shop.localhost` opens the service `web` of the project `shop`, without publishing a port.
- **[Networks](docs/reference.md#networks):** see who can reach what, test a connection from inside a container, and get told what is in the way. Cr8 also finds conflicts with your VPN, and databases that are open to other computers.
- **[USB devices](docs/reference.md#usb-and-other-devices):** share a device among several containers while they run. It comes back by itself after it was unplugged. On Linux, and for serial ports on a Mac.
- **[Graphics cards](docs/reference.md#graphics-cards):** AMD, Intel and NVIDIA on Linux, shared by as many containers as you like. NVIDIA needs only its driver, not the Container Toolkit.

### Protect

- **[Snapshots](docs/reference.md#snapshots):** save a database before you try something, and go back when it goes wrong.
- **[Backups](docs/reference.md#backups):** every volume, every day, into a folder of your choice.
- **[Updates](docs/reference.md#updates):** see which containers have a newer image and change over. If the new one does not run well, the old one comes back with its data.

### Stay in control

- **Change a container:** ports, folders and variables, without losing what was saved inside.
- **Free up space:** see everything with its size and when it was last used. Cr8 asks before it deletes, and never picks volumes by itself.
- **It cleans up after itself:** unused build leftovers go after a week, and logs stop at about 20 MB per container.
- **[AI tools](docs/reference.md#ai-tools-mcp):** let your assistant read logs, start containers and find problems over MCP.

## Where it runs

| System | Runs | How |
|---|---|---|
| Linux | Linux images | directly on your kernel |
| macOS | Linux images | in a Linux machine that is part of Cr8, starts in under 0.4 seconds and sleeps when idle |
| Windows Pro and Server | Windows images | directly on the Windows kernel |
| Windows Home | Linux images | in a Linux machine that is part of Cr8, without WSL |

Not every feature is on every system yet. See the limits of [Linux](docs/reference.md#linux-limits), [macOS](docs/reference.md#macos-limits), [Windows](docs/reference.md#windows-limits) and the [command line](docs/reference.md#command-line-limits).

## Install

Download the file for your system from the [newest release](https://github.com/Admin-or-Admin/Cr8/releases/latest) and unpack it.

| System | Then | It needs |
|---|---|---|
| Linux | `./cr8 install` | a 64-bit Intel or AMD processor, systemd, kernel 5.12 or newer with version 2 control groups (the default since about 2021), and `ip`, `iptables` and `curl`. The window needs Qt 6.8 or newer: `qt6-base` on Arch, `qt6-qtbase` on Fedora, `libqt6widgets6` and `libqt6network6` on Debian 13 |
| Windows | `.\cr8.exe install` | one restart, to turn on Windows' Containers feature. On Windows Home: its Virtual Machine Platform, and virtualization turned on in the BIOS |
| macOS | `xattr -dr com.apple.quarantine .` and then `./cr8 install` | an Apple processor and macOS 13 or newer |

The downloads are not signed yet. That is why macOS needs the `xattr` command, and why Windows may show a warning first.

On Linux and Windows, `cr8 install` asks for admin rights: through the Windows prompt, or on Linux through `pkexec`, or `sudo` where that is missing.
Run it as yourself, because the user who runs it is the one who may use Cr8. Add `--data D:\Containers` to choose
where images and volumes go, and `--temp FOLDER` for downloads.

On a Mac, `cr8 install` makes the command `cr8` work in every terminal; there is no service to set up and no password to give.
It downloads nothing. It also deletes the command line programs of Docker's that earlier versions of Cr8 used.

If Docker is also installed on your Linux computer, both run next to each other. Each has its own containers, images and
volumes. To see and control Docker's instead: `cr8 install --attach /var/run/docker.sock`. To go back: `cr8 install`.

To build it yourself, see [CONTRIBUTING.md](CONTRIBUTING.md#build-and-run).

## Quick start

    cr8                           # opens the window
    cr8 run -it alpine sh         # runs a container
    cr8 compose up -d             # starts the project in this folder
    cr8 compose watch -d          # builds it again whenever you save

On Windows Pro and Server, use Windows images, and note that the engine there cannot build images yet.

If you know `docker`, you know `cr8`: the commands and options are the same, and your compose files work. Cr8 adds its own:

| Command | What it does |
|---|---|
| `cr8 github run REPO` | clones a repository, builds it and starts it |
| `cr8 init` | writes a Dockerfile and a compose file for your project |
| `cr8 names on` | opens containers by name in the browser |
| `cr8 shell NAME` | opens a shell in any container |
| `cr8 device` | shares USB devices and graphics cards among containers |
| `cr8 snapshot save NAME` | saves how a volume is now |
| `cr8 backup on FOLDER` | saves every volume there each day |
| `cr8 upgrade` | shows which containers have a newer image |
| `cr8 clean` | shows what takes space, and what can go |
| `cr8 doctor` | looks for problems; `cr8 doctor 5432` says what uses a port |

Every command has `--help`, and the [reference](docs/reference.md) has the details. Editors and other tools made for Docker can [connect to Cr8](docs/reference.md#commands-of-its-own) too.

## Performance

Measured in December 2026. Your numbers will differ.

| | Cr8 | Docker |
|---|---:|---:|
| Run a container, Linux | **38 ms** | 333 ms |
| Memory of the idle engine, Linux | **3 MB** | 57 MB |
| Run a container, Mac | **15 ms** | 140 ms |
| Start the engine, Mac | **0.37 s** | 12.4 s |
| Memory of a project with 11 services, Mac | **2.9 GB** | 4.4 GB |
| Download that project's images, Mac | 127 s | **71 s** |

On the Mac, Docker ran in Colima; Docker Desktop was not measured. On Windows, starting a container takes about as long as with Docker.
[All results, and how we measured](docs/reference.md#tests-and-benchmarks).

## Contributing

Bug reports, ideas and pull requests are all welcome. [Open an issue](https://github.com/Admin-or-Admin/Cr8/issues/new/choose), or use **Community** in the window.

Each system has its own folder, so you can work on one without the others: `linux/`, `windows/` and `macos/`, plus `shared/`
and `window/` for what all of them use. [CONTRIBUTING.md](CONTRIBUTING.md) says how to build, test and send changes.
Pull requests go to the branch `dev`; `main` is always the newest release.
Report security problems [in private](SECURITY.md).

## License

The code is under the [Apache License 2.0](LICENSE). The name Cr8™ and the logo are not: see [TRADEMARK.md](TRADEMARK.md).
If you publish your own version, give it another name and logo.
The window uses Qt under the LGPL 3; its license is in [window/qt-license](window/qt-license).
Cr8 is not made by or connected to Docker, Inc.
