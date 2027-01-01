<p align="center"><img src="logo/cr8.svg" alt="" height="150"></p>

<h1 align="center">Cr8</h1>

<p align="center"><b>A container platform for Linux, macOS and Windows, with an engine of its own.</b><br>
Build, run and manage containers from one small program, in a native window or in the terminal. Written in Rust.</p>

<p align="center">
  <a href="#install"><img src="docs/icons/linux.svg" alt="Linux" height="52"></a>&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;
  <a href="#install"><picture><source srcset="docs/icons/macos-dark.svg" media="(prefers-color-scheme: dark)"><img src="docs/icons/macos.svg" alt="macOS" height="52"></picture></a>&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;
  <a href="#install"><img src="docs/icons/windows.svg" alt="Windows" height="52"></a>
</p>

<p align="center">
  <a href="https://github.com/Admin-or-Admin/Cr8/releases/latest"><img src="https://img.shields.io/github/v/release/Admin-or-Admin/Cr8?label=release&color=0969da" alt="Newest release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache%202.0-0969da" alt="License: Apache 2.0"></a>
  <img src="https://img.shields.io/badge/engine-Rust-b7410e?logo=rust&logoColor=white" alt="The engine is written in Rust">
  <img src="https://img.shields.io/badge/window-Qt%206-41cd52?logo=qt&logoColor=white" alt="The window is made with Qt 6">
  <a href="CONTRIBUTING.md"><img src="https://img.shields.io/badge/pull%20requests-welcome-2da44e" alt="Pull requests are welcome"></a>
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#quick-start">Quick start</a> ·
  <a href="#features">Features</a> ·
  <a href="#tests-and-benchmarks">Benchmarks</a> ·
  <a href="#use">Commands</a> ·
  <a href="#how-it-works">How it works</a> ·
  <a href="#contributing">Contributing</a>
</p>

<p align="center"><a href="https://admin-or-admin.github.io/Cr8/demo.mp4"><img src="docs/shots/demo-play.jpg" alt="Watch the demo: 48 seconds" width="820"></a></p>

<picture>
  <source srcset="docs/shots/dark.png" media="(prefers-color-scheme: dark)">
  <img src="docs/shots/containers.png" alt="The Cr8 window: containers with their state, ports, processor and memory use, and the log of the selected one">
</picture>

> [!IMPORTANT]
> **Cr8 is in beta.** It runs real projects, but it is young, and you will find rough edges. Do not keep the only copy of important data in it yet.
> [Tell us what breaks](https://github.com/Admin-or-Admin/Cr8/issues/new/choose), or ask in the [discussions](https://github.com/Admin-or-Admin/Cr8/discussions).

Nothing in Cr8 comes from Docker: not the engine, not containerd or runc, and also not the command line or Compose. Your images, Dockerfiles and compose
files work, and so do the commands you know, with a few [limits](#command-line-limits). There is no account and no paid plan, for people and companies alike.

| | Runs | How |
|---|---|---|
| **Linux** | Linux images | directly on the Linux kernel |
| **macOS** | Linux images | the same engine, in a small Linux machine that is part of Cr8 and starts in less than half a second. No Docker Desktop, OrbStack or Colima |
| **Windows** Pro and Server | Windows images | directly on the Windows kernel. Linux images do not run there yet |
| **Windows** Home | Linux images | the same small Linux machine, without WSL |

## The numbers

Cr8 against Docker's engine, on the same computer with the same images, measured in December 2026 before version 0.1.5. Bold is the better one.

| | Linux | macOS | Windows |
|---|---|---|---|
| **Run a container** | **38 ms**, Docker 333 ms | **15 ms**, Docker 140 ms | 8.35 s, Docker 8.42 s |
| **Run many** | 30 in a row: **0.27 s**, Docker 3.4 s | 30 at once: **0.12 s**, Docker 1.55 s | 10 at once: 84.5 s, Docker **79.7 s** |
| **Memory with no containers** | **3 MB**, Docker 57 MB | **322 MB**, and about 10 MB after a minute, Docker 1087 MB | **4.4 MB**, Docker 30.4 MB |
| **Compared with** | Docker 29.10.2 | Docker's engine in Colima 0.10.1 | Docker 29.10.2, its engine for Windows images |

On Windows, nearly all of the time is Windows itself, so both take about as long. [All measurements](#tests-and-benchmarks), also those where Docker wins, are below.

## Contents

- **Start:** [Features](#features) · [Install](#install) · [Quick start](#quick-start) · [Commands](#use) · [Coming from Docker Desktop or Colima](#coming-from-colima-or-docker-desktop-macos)
- **Develop:** [Hot reload](#hot-reload) · [Your GitHub repositories](#your-github-repositories) · [Projects without a Dockerfile](#without-a-dockerfile) · [A shell for every container](#a-shell-for-every-container) · [AI tools](#ai-tools-mcp)
- **Connect:** [Networks](#networks) · [Names in the browser](#names-in-the-browser) · [USB devices](#usb-and-other-devices) · [Graphics cards](#graphics-cards)
- **Look after your data:** [Snapshots](#snapshots) · [Backups](#backups) · [Updates](#updates) · Where things are kept on [macOS](#where-things-are-kept-macos) and [Windows](#where-things-are-kept-windows) · [Disk space](#disk-space-macos)
- **Measured:** [Linux](#linux-against-docker) · [macOS](#macos-against-docker-in-colima) · [Windows](#windows-against-dockers-windows-engine) · [Features](#other-things-we-measured) · [Tests](#what-is-tested)
- **Limits:** [Command line](#command-line-limits) · [Linux](#linux-limits) · [macOS](#macos-limits) · [Windows](#windows-limits)

## Features

**Develop**

- **[Hot reload](#hot-reload):** save a file, and Cr8 builds and swaps in the new version in the background. The page in your browser reloads too. If the build fails, the old version keeps running.
- **[Run any repository](#your-github-repositories):** clone, build and start one from GitHub with one click. If it has no Dockerfile, Cr8 looks at the code and writes one.
- **[A shell for every container](#a-shell-for-every-container):** also for small images that have no shell or tools.
- **Logs of a whole project:** all its containers in one log, in the order things happened, to search and to clear.
- **A map of a project:** which containers talk to each other right now, at which port, and how much data flows.

**Connect**

- **[Networks](#networks):** see who can reach what, and test a connection from inside a container. If it fails, Cr8 says why.
- **[Names in the browser](#names-in-the-browser):** `http://web.shop.localhost` opens the service `web` of the project `shop`, without publishing a port.
- **[USB devices](#usb-and-other-devices) and [graphics cards](#graphics-cards):** share one among several containers, also while they run.

**Look after it**

- **[Snapshots](#snapshots):** save a busy database in half a second, and go back when a migration goes wrong.
- **[Backups](#backups):** every volume, on a schedule, into a folder of your choice, as plain `.tar.gz` files.
- **[Updates](#updates):** see which containers have a newer image, change over, and go back. Cr8 goes back by itself if the new one does not run.
- **Free up space:** everything that can be deleted, with its size and when it was last used. Nothing goes before you say yes.

<p align="center"><img src="docs/shots/map.png" alt="The map of a project: web calls api at port 8080, and api calls db at port 5432, with the data that flows between them" width="820"></p>

Which of these work on your system is in the limits for [Linux](#linux-limits), [macOS](#macos-limits) and [Windows](#windows-limits). The engine for Windows images is the youngest, and can do the least.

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

    cr8                                         # opens the window
    cr8 run -d --name web -p 8080:80 nginx      # http://localhost:8080
    cr8 ps
    cr8 logs web
    cr8 rm -f web

With a project that has a compose file:

    cr8 compose up -d
    cr8 compose watch -d                        # hot reload: save a file, and the new version is built and running

With one that has no Dockerfile at all, `cr8 init` writes one. On Windows Pro and Server, use Windows images, such as `cr8 run --rm hello-world`.

## What people complain about, and what Cr8 does

These are problems people often report with Docker and Docker Desktop, and what Cr8 does about them.

| The complaint | What Cr8 does |
|---|---|
| [The disk fills up](https://forums.docker.com/t/docker-eating-up-space-like-crazy/145537), and it is hard to find out what may go | `cr8 clean`, or "Free up space" in the window, shows everything with its size and when it was last used, and asks before it deletes. It never picks volumes by itself |
| On a Mac, [deleting images does not make the disk file smaller](https://dev.to/nixeton/docker-ate-your-disk-reclaiming-20-50gb-on-macos-4k86) | Space goes back to the Mac after you delete something. A new disk takes 10 MB, not 2.1 GB |
| Leftovers of builds and endless logs pile up | Build leftovers go after a week without use. Hot reload deletes the version before. Logs stop at about 20 MB per container |
| [Logs cannot be cleared](https://github.com/moby/moby/issues/27414) without looking for a file as root | `cr8 logs --clear NAME`, or the bin beside the log in the window |
| Everything sits on the system drive | You choose where images, volumes and temporary files go, also later on a [Mac](#where-things-are-kept-macos) or [Windows](#where-things-are-kept-windows) |
| It needs a lot of memory, even when idle | The idle engine takes 3 MB on Linux. On a Mac, the Linux machine stops after a minute with nothing to do, and then about 10 MB are left |
| It starts slowly | On a Mac the engine is ready in less than half a second instead of 12.4 s, and a container runs in 15 ms instead of 140 ms. On Linux a container starts in 38 ms instead of 333 ms |
| [Compose Watch misses changes](https://forums.docker.com/t/compose-watch-only-detecting-new-files/140840), or [restarts other services too](https://github.com/docker/compose/issues/11695) | [Hot reload](#hot-reload) compares the files themselves, on your timer, and replaces only the service that changed |
| Files made by a container [belong to root](https://github.com/moby/moby/issues/2259) | On Linux, one tick or `--label cr8.own-files=true` makes them yours |
| A port is taken, and nobody says by what | `cr8 doctor 5432` tells you |
| Containers cannot reach each other, and [the only answer is "connection refused"](https://pythonspeed.com/articles/docker-connection-refused) | Networks, Check in the window tries the connection from inside the container, and says [what is in the way](#networks) |
| A network [has the same addresses as the VPN](https://www.lullabot.com/articles/fixing-docker-and-vpn-ip-address-conflicts), and cannot be changed | The window warns, and gives the network other addresses with one click. Also `cr8 network move` |
| ["All predefined address pools have been fully subnetted"](https://github.com/docker/for-linux/issues/599) | Cr8 has 768 ranges to choose from, also with a VPN that takes all traffic, and one button deletes the networks nothing uses |
| Published ports are open to the whole network, and nobody notices | The window lists every port with who can reach it, warns about databases, and closes one with one click |
| Two projects want the same port, and [containers cannot be opened by name](https://github.com/docker/for-mac/issues/155) | `cr8 names on`: `http://web.shop.localhost` leads to the service `web` of `shop`, [without publishing a port](#names-in-the-browser) |
| To change a port or variable, the container has to be made again | Select it and press Change. What was saved inside stays |
| Volumes cannot be renamed | `cr8 volume rename A B`, instantly |
| Updating an image means making the container again, and there is no way back from a bad update | `cr8 upgrade NAME` keeps everything else, and goes back by itself when the new image does not run well. [How it works](#updates) |
| [USB devices](https://github.com/orbstack/orbstack/issues/43) are hard to pass on, vanish when they are plugged in again, and belong to one container | Cr8 takes a device in and [shares it](#usb-and-other-devices) among several containers, also while they run. On a Mac: [serial ports](https://github.com/docker/for-mac/issues/900) only |
| [Graphics cards](https://github.com/docker/compose/issues/6691) need a toolkit of their own and changes to the engine's settings | On Linux, `--gpus` and compose files [work without setup](#graphics-cards), for AMD, Intel and NVIDIA. A running container can get a card as well |
| Volumes have no backups of their own, and people put together scripts | `cr8 backup on FOLDER` saves them every day, deletes the oldest, and [puts one back](#backups) with one command |
| Small images have [no shell to look around with](https://edu.chainguard.dev/chainguard/containers/videos/debugging_distroless/) | `cr8 shell NAME` opens one [beside the container](#a-shell-for-every-container), with tools |
| A container starts slowly, and you cannot see why | `cr8 why NAME` shows where the time goes |
| Accounts, and paid plans for larger companies | None. Cr8 is free and open source, for everyone |

What it cannot do yet is listed as openly: [command line](#command-line-limits), [Windows](#windows-limits), [Linux](#linux-limits), [macOS](#macos-limits).

## Use

`cr8` opens the window, a Qt program that looks like the rest of your desktop. The commands are the ones you know from `docker`, with
the same options: `cr8 ps`, `cr8 run -it alpine sh`, `cr8 compose up -d`. They are written from scratch, and part of the same small program.
Each has `--help`; [what they do not do](#command-line-limits) is listed below.
`cr8 help` lists the extra commands. The window and the command line always show the same engine.

| Command | What it does |
|---|---|
| `cr8 why NAME` | shows where a container's startup time goes |
| `cr8 clean` | shows where everything is and what can be deleted, then asks; `--volumes` and `--all-images` show more, `--unused-for 30d` only what was not used for that long |
| `cr8 volume rename A B` | renames a volume, instantly |
| `cr8 network move NAME` | gives a network [other addresses](#networks), for example when a VPN uses the same |
| `cr8 names on` | opens containers [by name](#names-in-the-browser) in the browser, without publishing ports |
| `cr8 logs --clear NAME` | deletes what a container has written so far; `cr8 compose logs --clear` does it for a whole project |
| `cr8 snapshot save NAME` | keeps how a database or other volume is, to [go back to it](#snapshots) later |
| `cr8 shell NAME` | opens a container's shell, or one [beside it](#a-shell-for-every-container) when its image has none |
| `cr8 device` | [USB devices and graphics cards](#usb-and-other-devices): take one in, and connect it to as many containers as you like |
| `cr8 backup on FOLDER` | saves every volume there each day, and deletes the [oldest backups](#backups) |
| `cr8 upgrade` | shows which containers have a newer image; `cr8 upgrade NAME` [changes over to it](#updates), and `--undo` goes back |
| `cr8 github run REPO` | clones a repository of yours, builds it and starts it, [all at once](#your-github-repositories) |
| `cr8 init` | writes a Dockerfile and a compose file for a project that has [none](#without-a-dockerfile) |
| `cr8 settings` | on a Mac and Windows: where things are kept, and on a Mac and Windows Home how much containers may use |
| `cr8 doctor 5432` | says what is using or blocking a port |

When you run an image from the window, **Parameters** takes the same options as `cr8 run`, such as `-it --memory 512m`, and the button beside it
explains them all. **Command** is what the container runs when it starts, instead of the image's own command.

Select a project in the window to read the logs of all its containers as one, in the order things happened. The search field finds a word in all
of them, and the bin beside it clears the log.

To see what is in a volume, open Volumes in the window and press the folder in its row. You can look at text files there, and save a copy of any file.
Nothing can be changed there. When Cr8 controls another engine on a Mac, a large folder takes a while, because that engine hands out all of it.

With Cr8's own engine, so not when it controls another one:

- The window can change a container's ports, folders, variables and restarts: select it and press Change. The container
  keeps its name and what was saved inside. When the compose file it came from changes, that file counts again.
- The window shows when an image was last used, and can tick what was not used for a week, a month or three months.
- `--label cr8.restart-unhealthy=true` restarts a container whose health check keeps failing.
  The label `autoheal=true` works too.

On Linux also:

- `--label cr8.own-files=true`: files the container makes in shared folders belong to that folder's
  owner, so to you. Leave it off for images that ask for a `PUID`, because they already do this themselves.
- `host.docker.internal` leads to your computer without any setup. It reaches programs that listen on every address,
  not those that only listen on 127.0.0.1.
- A container sees the real address of whoever connects to its published ports.
- Logins from `cr8 login` are kept in the Mac's keychain, in the keyring on Linux (with `secret-tool`, from libsecret), and on
  Windows encrypted for your account. A Linux without a keyring has them in `~/.cr8/logins.json`, which only you can read, and says so.
  Those from an earlier version move by themselves.
- A container may have 8192 processes and threads, so that one gone wild cannot stop the computer. `--pids-limit` changes that, and `-1` takes it away.
- `--device /dev/X:/dev/X:r` really is only for reading, and a container can open no other devices than those it was given.
- Nothing can be mounted over `/proc`, and over `/sys` only what this computer has in its own `/sys`.
- `cr8 build --secret id=token,src=FILE --ssh default` works with `RUN --mount=type=secret` and `type=ssh`.

Both labels are ticks in the window as well, and work in compose files under `labels:`.

Cr8 does not need a `docker` command. Editors and other tools that bring their own can connect to Cr8, because it understands the same requests:

    docker context create cr8 --docker host=npipe:////./pipe/cr8     # Windows
    docker context create cr8 --docker host=unix:///run/cr8.sock     # Linux
    docker context create cr8 --docker host=unix://$HOME/.cr8.sock   # macOS

## Hot reload

    cr8 compose watch -d                 # looks for changes every second, in the background
    cr8 compose watch -d --every 5s      # your own timer, from 100ms up; it is remembered for the project
    cr8 compose watch -d --page 3000     # also reloads the page in your browser
    cr8 compose watch --status           # what happened last, and --stop ends it
    cr8 compose watch --now              # builds at once, without waiting for the timer

In the window, **Hot reload** in the sidebar has all of this for every project: on and off, the timer, the page, which services, building now, and the
log with the output of a failed build. A change to the timer counts at once. "Open a project" starts one from its compose file. The lightning button on a project leads there too.
It goes on when you close the window. `cr8 compose up --watch` does the same in a terminal, with the logs in front.

It needs no setup. Every service with a `build:` is built again when a file in its folder changes, and what `.dockerignore`
lists does not count. While that happens:

- **You keep working.** The old container runs until the new image is ready. Only the changed service is replaced, and nothing else restarts.
- **A mistake breaks nothing.** If the build fails, the old version keeps running. The page and `--status` show the error.
- **It is quick.** In our test, 0.36 s from saving a file to seeing it, with a timer of 200 ms and a small build. Your own build
  steps, like installing packages, come on top when they have to run again.
- **It is light.** Watching the 171 files of a project with 11 services every second took 0.1 s of processor time in 16 s, and 13 MB of memory.
- **It leaves nothing behind.** The image and the build steps that the new version replaced are deleted.

With `--page 3000`, open `http://localhost:3000` in any browser, as always. The page reloads itself when the new version answers. A page that was
open before needs one reload by hand first. This is only so on your computer and while hot reload is on; other visitors get the page unchanged.
`--page 8000:3000` shows it at a second address instead, and leaves port 3000 alone.
What the page asks the project's other services then goes through that address too, so logging in works even if they only accept requests from port 3000.

`develop.watch` in compose files works too, with `sync`, `sync+restart`, `sync+exec`, `restart` and `rebuild`. With `sync`, changed files are copied
into the running container without any build. Changes to the compose file and `.env` are applied as well. `cr8 compose stop` and `down` also end hot reload.
On Windows, only the actions without a build work, because the engine there cannot build images yet.

## Your GitHub repositories

<p align="center"><img src="docs/shots/github.png" alt="The GitHub page: a list of repositories, some with a button to build and run them" width="820"></p>

**GitHub**, at the bottom of the window's sidebar, shows all your repositories once you connect your account, also private ones and those of your
organizations. "Build and run" clones one, builds it and starts it with one click. The first time, it asks which folder your repositories go into.
After that, the row links to the page. The same in a terminal:

    cr8 github login                 # connect; --gh uses the login of GitHub's program gh, --token-stdin an access token
    cr8 github repos                 # all of them, and which ones Cr8 can run
    cr8 github folder ~/code         # where they go
    cr8 github run me/shop           # clone, build and start. Also takes an address, and --to DIR
    cr8 github clone me/shop         # only clone
    cr8 github logout

- **It uses the project's own compose file or Dockerfile** if there is one in the main folder. Otherwise Cr8 [looks at the code](#without-a-dockerfile).
  With only a Dockerfile, the ports it names under `EXPOSE` are opened for this computer alone: port 80 at 8080, and others at the same number if that is free.
- **Running it again gets what is new.** If you changed files yourself and git cannot bring both together, yours stay and are what runs.
- **Settings:** if there is an `.env.example` and no `.env`, it is copied, and Cr8 says so. Passwords that are not in there are up to you.
- **It never replaces something else:** not a folder with other files, and not the containers of another project with the same name.
- **The login** is kept where other logins are, never in a file that others can read. It is never in a clone or on a command line.
  With `--gh` it stays with `gh`. The access that GitHub calls `repo` also allows writing, because there is none for only reading private repositories. Cr8 never writes.
- It needs `git` and `curl`. A company's own GitHub works with `CR8_GITHUB=https://github.example.com`.
- On Windows, only projects that build nothing work, because the engine there cannot build images yet.

Whatever you run this way is the code from that repository, and a compose file can ask for folders of your computer. So run only what you trust.

### Without a Dockerfile

Most projects have none. Cr8 then looks at the files, says what it found, and writes the Dockerfile and compose file itself, into `~/.cr8/github` and not into
your clone. The window shows them under "Show how Cr8 builds it", where one click puts them into the project. This also works without GitHub:

    cr8 init --print                 # show what it would write for this folder
    cr8 init                         # show it, ask, and write it. Never over a file that is there

| It knows | It looks at |
|---|---|
| Node.js, with npm, Yarn, pnpm or Bun; also Next.js, Vite, Angular and others | `package.json` and lock files, `.nvmrc`, where the code listens |
| Python: Django, Flask, FastAPI, Streamlit, Gradio, scripts | `requirements.txt`, `pyproject.toml`, `Pipfile`, or what the code imports |
| Go, Rust, PHP, Java with Spring Boot | `go.mod`, `Cargo.toml`, `index.php`, `pom.xml` or `build.gradle` |
| Web pages | `index.html` |

- **Several programs** in folders of their own, like `server` and `client`, all start together. A `Procfile` counts too.
- **Databases:** if a program uses PostgreSQL, MySQL, MongoDB or Redis, one starts beside it, and the usual settings such as `DATABASE_URL` lead there.
  If your `.env` names a database somewhere else, that one is used instead.
- **It looks whether it works:** if the program stops, you get its last words. If nothing answers at its port after a minute, it says so.
- **It is a guess.** Projects that need other settings, keys or system packages need a hand: `cr8 init` gives you the files to change.
- Desktop programs, phone apps, firmware, and C or C++ programs cannot be run this way. The list says so where the names of the files show it.

## Networks

<p align="center"><img src="docs/shots/network-check.png" alt="The Check tab: a network with the same addresses as a VPN, two databases open to other computers, and a connection test that works" width="820"></p>

**Networks** in the window's sidebar has three parts:

- **Networks:** each with its addresses, the containers in it, and the names they have for each other. Make one, connect several containers at once,
  also with other names or a fixed address, disconnect them, and delete what nothing uses. Nothing restarts when you connect a container.
- **Published ports:** every port on this computer, who can reach it, and which stopped container wants one that is taken. "Only for this computer" and
  "Open to other computers" change that without making the container again; it restarts for it. A field says what uses any port, also when it is no container.
- **Check:** says when a network has the same addresses as your Wi-Fi or VPN, when other computers can connect to a database, when a
  container cannot start because its network was deleted, and when containers cannot find each other by name.

A network made with `--internal` (in compose files `internal: true`) is closed: its containers reach each other, but not the internet, your computer, or the
published ports of other containers, and they only find the names of containers. Ports that they publish themselves still work.

There you can also **test a connection** from a container to another one, to the internet or to this computer. If it fails, Cr8 says why: no network in common,
nothing listens on that port and on which it does, the program only listens on 127.0.0.1, or names do not work. It uses `bash`, `curl` or `nc` in the
container; without any of them it says what the settings tell.

    cr8 network move shop                 # other addresses, any that are free
    cr8 network move shop 10.50.0.0/24    # or these

This stops the containers in the network, and starts them again with the same names. It is refused while one of them has a fixed address.
On a Mac, the engine does not see the Mac's own networks, so choose the addresses in the window, which does.
A compose project gets another range after `compose down`; to keep one, write it into its file.
When a running container leaves the first of its networks, its published ports can stop answering until it restarts.

### Names in the browser

    cr8 names on                  # http://web.shop.localhost is the service web of the project shop
    cr8 names                     # every address there is
    cr8 names on --port 8000      # when something else has port 80: http://web.shop.localhost:8000
    cr8 names off

In the window: Networks, Names. It is off until you turn it on, and then stays on.

- **No published ports**, so two projects never want the same one. A container outside of compose is `http://NAME.localhost`. Names further down, like
  `en.web.shop.localhost`, lead to the same container.
- **The port in the container** is the one its image or compose file names under `EXPOSE`, `ports` or `expose`. With several, the one that web programs
  usually have. If there is none or it is the wrong one, say it: `--label cr8.port=3000`. `--label cr8.name=shop` gives a container another name.
- **Only for this computer, and only for web programs** (HTTP and WebSocket). There is no HTTPS yet. Other websites may link to these addresses, but Cr8 refuses
  what they try to load or send there in the background.
- **Browsers know these names by themselves.** Some other programs do not, mostly on Linux; `curl` does.
- With another engine on a Mac, only containers with a published port can be opened this way.

## Snapshots

Save how a database is before you try something, and go back if it goes wrong. In the window: Volumes, the camera saves, and the arrow beside it goes back.
In a terminal, with the name of a volume or of the container that uses it:

    cr8 snapshot save shop-db-1 before the migration
    cr8 snapshot ls
    cr8 snapshot restore shop-db-1        # the newest one, or name one; asks first

- **Saving** pauses the containers that use the volume, until its files are copied. A PostgreSQL database with 918 MB of files, busy with 7,000 changes
  a second, was saved in 0.5 seconds on an M2, without a failed change.
- **Going back** stops these containers and starts them again. For the same database that took 1.5 seconds, and the numbers in it added up.
  How it was just before is saved first, so this can be undone too. The last three of those are kept.
- **Room on the disk:** files that did not change since the last snapshot are kept only once. On a Mac, snapshots are also compressed, unless the disk
  is from a version that did not compress images yet.
- **They stay when the volume is deleted**, and `restore` then brings it back. So deleting a volume does not delete the data in its snapshots: that is
  `cr8 snapshot rm`, or "Free up space", which lists snapshots without a volume.
- A snapshot is on the same disk as the volume, so it is no backup. For that there is `cr8 volume export`.
- It works with Cr8's own engine on Linux and macOS, not on Windows yet. A container started with `--rm` has to be stopped by you before going back.

## A shell for every container

Small images often have no shell and no tools, so `cr8 exec` finds nothing to run. `cr8 shell NAME`, and the Shell button in the window, then
open one in a second container beside it:

    cr8 debug web                               # a shell with the tools of Alpine
    cr8 debug --image nicolaka/netshoot web     # or with those of any other image
    cr8 debug web ps                            # or one command

It sees the container's processes and network, and starts in `/proc/1/root`, which is the container's own `/`. In Alpine, `apk add` gets more tools,
if the container can reach the internet. When you leave, nothing stays behind. What you change below `/proc/1/root` is really changed.

The container has to run for this. Windows containers have no such shell. `cr8 run --pid container:NAME` works too, as with Docker.

## USB and other devices

<p align="center"><img src="docs/shots/devices.png" alt="The Devices page: an Arduino that is not shared, an unplugged drive, and a Zigbee stick that two containers share" width="820"></p>

    cr8 device                                  # what is plugged in, and who shares what
    cr8 device add usb:1a86:55d4:12345 --name zigbee
    cr8 device connect zigbee homeassistant zigbee2mqtt
    cr8 device disconnect zigbee homeassistant
    cr8 device rm zigbee                        # a drive can be unplugged after this

In the window it is the page **Devices**. Cr8 takes a device in under a name, and you connect it to any number of containers, before or while they
run. No restart is needed, and no `--privileged`. A container that is made again under the same name, as Compose does, still has it.

- In a container, the device is at `/dev/cr8/NAME`, which stays the same, and also at its usual place, like `/dev/ttyUSB0`.
- A **drive** is mounted once, by Cr8, and every container sees its files at `/media/NAME`. It is not let go while a program still uses it.
- After it was unplugged and plugged in again, the containers have it back within seconds. A program that had it open has to open it again.
- Several containers can have a device open at once, but Cr8 cannot make a device do two things at a time. Many cameras only serve one program,
  and what two programs write to one serial port gets mixed.
- What is not USB can be added by its path: `cr8 device add /dev/ttyS0`.

**On a Mac** this works for devices with a serial port: Arduinos, Zigbee and Z-Wave sticks, USB to serial cables. macOS only lets programs with a
permission from Apple pass on whole USB devices, and Cr8 has none. What such a port sends goes to every container that has it, and the speed is
the one that a container sets. The lines DTR and RTS are not passed on, so flashing a board that needs them to reset itself does not work from a
container. **On Windows** this does not work yet.

### Graphics cards

    cr8 run --gpus all ollama/ollama            # or a number, or '"device=0"'
    cr8 device add gpu:0000:01:00.0 --name card
    cr8 device connect card ollama jellyfin     # also while they run

On Linux, cards are in the same list. Any number of containers can use a card at the same time, and share its memory. Compose files that ask for one,
with `gpus: all` or below `deploy`, work as they are.

- **AMD and Intel** need nothing else. For AMD's ROCm, `/dev/kfd` comes along.
- **NVIDIA** needs its driver on this computer, but no Container Toolkit: Cr8 gives the container the driver's files for CUDA, video and `nvidia-smi`, which
  it can only read. Those for drawing (OpenGL, Vulkan) are not among them, and images built on Alpine cannot use them. A program that already runs
  has to start again to see the card.
- **On a Mac and on Windows** containers cannot use the graphics card. They run in a small Linux machine that has none.

## Backups

Snapshots are on the same disk as the volumes. For the day that disk breaks, Cr8 also saves volumes to a folder of your choice, best on another drive:

    cr8 backup on /Volumes/Backup --every 1d --keep 7      # --skip VOLUME leaves one out
    cr8 backup                                             # how it is going
    cr8 backup now
    cr8 backup restore shop_pgdata                         # the newest, or name one from: cr8 backup ls shop_pgdata
    cr8 backup off

In the window it is under Volumes, **Backups**. The background service makes them, also while the window is closed. When the computer was off or
asleep at the time, it catches up.

- Every backup is a plain `.tar.gz` that any program can open. The files are only readable by you, and are not encrypted.
- A database is only paused for the moment that its snapshot takes. For that time, the disk needs room for a copy of the volume.
- Only volumes with a name are saved, not those that a container made for itself, and not folders of your computer.
- The oldest go only once there is a new one, and only files that Cr8 named itself.
- When the drive is not connected, nothing is written anywhere else, and `cr8 backup` and the window say so.
- Windows containers, and other engines that Cr8 controls, have no snapshots. Containers are paused there until the backup is written, where that is
  possible, and restoring means deleting the volume and using `cr8 volume import`.

## Updates

A name like `postgres:17` stands for a new image every few weeks, and containers do not notice. `cr8 upgrade`, or **Updates** in the window, asks
the registries which of your containers have a newer one. Nothing is downloaded for that, and nothing changes by itself.

    cr8 upgrade                 # what has a newer image
    cr8 upgrade web             # change over to it; --all for every container
    cr8 upgrade --undo web      # back to how it was; --keep-data leaves the volumes as they are now
    cr8 upgrade --done web      # the update is good: deletes what was kept to go back

The container keeps its id, name, settings, networks and volumes. What came from the old image, such as its variables and start command,
comes from the new one. Before the change, Cr8 stops the container and takes a [snapshot](#snapshots) of each of its volumes.

If the container ends in the first 5 seconds, or its health check fails, the old image, files and volumes come back by themselves, and you
see its last words. Otherwise you can still go back until the next update. After a new version of a database has changed its files, that is
what makes the old version able to read them again.

- What a container saved inside itself, outside of volumes, is not taken along to the new image. It is there again after `--undo`.
- Folders of your computer that a container uses are not saved. `cr8 upgrade` names them.
- Cr8 looks for a newer image of the same name: `postgres:17` never becomes `postgres:18`. An image with a checksum in its name always stays the same.
- Private images need `cr8 login`, as for a download.
- This does not work for Windows containers yet, nor when Cr8 controls another engine.

## Where things are kept (macOS)

The window has these under Settings, and the command line under `cr8 settings`:

    cr8 settings storage /Volumes/SSD/Cr8    # moves images, containers and volumes there
    cr8 settings temp /Volumes/SSD/temp               # downloads and builds
    cr8 settings memory 4g
    cr8 settings cpus 4
    cr8 settings sleep 1                              # minutes with nothing to do before it stops; "off" never stops
    cr8 settings tidy 7                               # days before unused leftovers of builds go; "off" keeps them

- A move to another drive copies first and checks the copy. The original is deleted only after the engine runs from the new place.
  Other files in those folders are never touched.
- If the drive is not connected, Cr8 says so. It never starts empty in its place, unless you ask with `--new`.
- The drive must have the format APFS or Mac OS Extended.
- Without a choice of your own it is all in `~/Library/Application Support/Cr8`.
- Everything is in one file, `cr8.img`. It grows as needed and shrinks again a few seconds after something is deleted.
  Finder shows the size it may grow to; `cr8 settings` shows what it really takes.

## Where things are kept (Windows)

The window has these under Settings, and the command line under `cr8 settings`:

    cr8 settings storage D:\Cr8      # moves images, containers and volumes there
    cr8 settings temp D:\Cr8-temp    # downloads and builds; "default" keeps them with the rest

- Running containers stop for this. Those with a restart policy come back by themselves.
- On the same drive a move is done at once. To another drive it is a copy, and the original stays until you delete it.
- The new folder must be empty or not there yet, on a drive of this PC with the format NTFS.
- Without a choice of your own it is all in `C:\ProgramData\Cr8`.
- Windows Home also has `memory` and `cpus`, for its Linux machine. Windows containers use the PC's directly.

## Disk space (macOS)

What happens by itself:

- Images are stored compressed. PostgreSQL's takes 199 MB instead of 498 MB. Volumes are not, because that made databases less than half as fast.
- Deleted data gives its space back to the Mac.
- Temporary files go when a download or build ends. What a crash leaves behind goes at the next start.
- The build cache, and images that lost their name to a newer build, go when nothing used them for a week.
- A container's log keeps at most about 20 MB.

It never deletes containers, volumes or images with a name by itself. For those, use Free up space in the window, or `cr8 clean`. It separates
what can be downloaded or built again from what may hold something of yours, and nothing goes before you say yes.
Do not delete files in Cr8's folder by hand.

To remove Cr8: `cr8 uninstall` stops it and deletes its settings and tools, but keeps your images and volumes and says where they are.
`cr8 uninstall --data` deletes those too. Then delete the program.

## Coming from Colima or Docker Desktop (macOS)

Cr8 starts empty and does not touch what the other one has. Compose files work as they are: `cr8 compose up -d`.
Stop the other one first if both would publish the same ports. To take a volume along:

    cr8 settings engine auto                          # with the other engine running
    cr8 volume export NAME NAME.tar.gz
    cr8 settings engine own
    cr8 volume import NAME NAME.tar.gz

## If something goes wrong (macOS)

- `cr8 doctor` looks for problems, `cr8 doctor 8080` says what uses a port.
- `cr8 engine stop` stops everything; the next command starts it again.
- A large project can need more than the usual quarter of the Mac's memory (at least 2 GB): `cr8 settings memory 4g`.
- The logs are `service.log` and `machine.log` in `~/Library/Application Support/Cr8`.
- After an update, run `cr8 engine stop` and `pkill -f "cr8 daemon"`, so that the new version starts.

To use another engine: `cr8 settings engine auto` follows Docker Desktop, OrbStack or Colima, whichever runs. `cr8 settings engine own` goes back.

## AI tools (MCP)

    claude mcp add cr8 -- cr8 mcp

Tools: `overview`, `logs`, `why_slow`, `start_and_wait`, `cr8`, `disk`, `port`. The `cr8` tool can run any
of the commands, including those that delete things, so keep your AI tool's confirmation prompts on.

## Command line limits

- Not there: `buildx`, `swarm` and everything that belongs to it, `context`, `plugin`, `manifest`, `search`, `trust` and `scout`.
- Images are built from a folder or from a Dockerfile on standard input, not from a web address.
- Compose does not have `events`, `publish`, `provider`, `models` and `post_start`/`pre_stop` yet. Everything else that
  compose files usually have works: profiles, `extends`, `include`, several files, `.env`, health conditions, secrets and configs.

## Windows limits

On Windows Home, the [Linux limits](#linux-limits) count instead, and:

- Containers can use folders on every built-in drive. `C:\Users` is `/mnt/c/Users` in there. The Linux machine only sees the folders that a container uses.
  After an update from a version that shared whole drives, that counts from its second start on.
- Programs in a container do not notice when a file in such a folder changes on Windows. Those that look at the files themselves now and then do; `cr8 compose watch` works too.
- The machine may use a quarter of the memory, between 2 and 8 GB. Large projects need more: change it under Settings in the window, or with `cr8 settings memory 5g`. Its disk may use up to 256 GB. The file gets smaller again when the machine stops, a minute after the last container and window.
- Services that listen only on 127.0.0.1 of Windows cannot be reached from a container.

The engine of the other editions cannot do this yet:

- build or commit images, or import them from a file
- `cr8 cp`
- UDP ports limited to one address
- pause containers: Windows can only do that with virtual machines
- share the load between several copies of a compose service: its name leads to the first one
- make extra networks. All containers share one, `nat`, and compose puts every service there

An image must be made for your Windows version or a compatible older one.

**Only run images there that you trust.** These containers share the kernel of Windows (process isolation), and Microsoft does not call that a
border against hostile programs. Cr8 cannot run them in virtual machines (`--isolation=hyperv`) yet. Protections that Windows containers
do not have are refused, not ignored: `--read-only`, `--cap-drop`, `--security-opt`, `--pids-limit`, `--tmpfs` and others like them.

The folder with images and volumes is only open to admins and the system.

## Linux limits

- Images you load, save or push may get a new id, because layers are packed again.
- Images are built by the engine itself, not by BuildKit. Dockerfiles with several stages, heredocs and
  `RUN --mount=type=cache|bind|tmpfs|secret|ssh` work, also build secrets in compose files. Images for other processors do not.
- Networks are bridges with IPv4 inside. No overlay, macvlan or IPv6 networks. Published ports do listen on IPv6.
- Connections through localhost to a published port come from the network's gateway, as with Docker.
- No plugins, Swarm, or `exec --privileged`. AppArmor and SELinux profiles are not applied; containers are held
  in by namespaces, dropped rights, a system call filter and hidden kernel files.
- Stopping the service stops the containers. Those with a restart policy come back with it.

## macOS limits

- The Linux limits count here too.
- Images for Intel run through Apple's Rosetta, if that is installed (`softwareupdate --install-rosetta`).
- Containers can use folders in `/Users`, `/Volumes` and `/private` (so also `/tmp`). `cr8 settings folders` changes that.
  The Linux machine only sees those that a container uses: the folder itself, the one around a single file, or a compose project.
  After an update from a version that shared all of them, that counts from its second start on.
- Up to 16 folders can be added while containers use all of them. After `cr8 engine stop` there is room again.
- `host.docker.internal` reaches programs on the Mac that listen on every address, not those that only listen on 127.0.0.1.
- `cr8 build --ssh` does not work, and a container does not see the real address of whoever connects.
- It has only been tried on Apple processors. Intel Macs need `cr8 settings engine auto` and another engine.

## How it works

`cr8 daemon` is a background service that owns a local pipe or socket. On Windows the engine is part of that service: it
downloads images from the registry itself and starts containers through Windows' own container functions. On Linux it is
too: it stacks image layers with the kernel's overlay file system, and separates containers with namespaces and control
groups. When a container is created, the service adds a one-second health check for the startup phase, unless you set your own. Docker's default first check comes after
30 seconds, and everything that depends on the container waits for it.

On a Mac the service starts a small Linux machine (Alpine's kernel and a few megabytes of programs) through Apple's
Virtualization framework, and the engine runs in there. The two talk over a direct line between machine and Mac, not over the network.
Memory that Linux has used once stays with the machine until it stops: macOS does not take it back earlier, also when Linux offers it.
So Cr8 keeps its own use small, and stops the machine when no container runs and nothing is connected for a minute. The next command starts it again.
On Windows Home it is the same Linux machine, on the part of Windows that also carries Hyper-V, and Windows does take unused memory back.

When a shared file changes on the Mac, the service tells Linux, so programs that reload by themselves notice.

Whoever can use Cr8 can control the engine, which equals admin rights on that computer. Only the user who
installed it, and admins, can connect.

## Tests and benchmarks

Measured in December 2026, on computers in normal use, not in a lab. Times are medians. **Bold** is the better one. "About the same" means less than 5% apart.
The measurements were made before the features that came after version 0.1.4. Your numbers will differ.

| | Computer | Compared with |
|---|---|---|
| **Linux** | A laptop with CachyOS, kernel 7.3.9 | Docker 29.10.2 |
| **macOS** | A MacBook with an M2 and 8 GB of memory | Docker's own engine in Colima 0.10.1. Docker Desktop was not measured |
| **Windows** | A PC with Windows 11 Pro, build 26300 | Docker 29.10.2, its engine for Windows images |

Windows Home was not measured.

### Linux against Docker

Both ran the same images through the same `docker` command, so this compares only the engines.

| | Cr8 | Docker | Difference |
|---|---:|---:|---|
| `run --rm hello-world` | **38 ms** | 333 ms | 8.8 times faster |
| The same without a network | **21 ms** | 304 ms | 14 times faster |
| 30 runs, one after the other | **0.27 s** | 3.4 s | 13 times faster |
| Processor time of the engine per run | **10 ms** | 159 ms | 16 times less |
| Memory of the idle engine | **3 MB** | 57 MB | 19 times less |
| Highest memory during the tests | **20 MB** | 383 MB | 19 times less |
| First download of `hello-world` | **1.3 s** | 2.3 s | 1.8 times faster |
| Pulling it again | **0.6 s** | 1.3 s | 2.2 times faster |

The command line, each with its own:

| | Cr8 | Docker | Difference |
|---|---:|---:|---|
| `ps` | **1.6 ms** | 9.8 ms | 6 times faster |
| `run` | **29 ms** | 42 ms | 1.4 times faster |

A download through a published port of Cr8 reached about 8 GB/s.

### macOS against Docker in Colima

Both had 4 processors, 4 GB and a new, empty disk. Memory is what macOS counts for the whole Linux machine. Docker was measured on 28 December 2026, and Cr8
on 29 December, after [the changes below](#what-made-it-faster-on-a-mac).

| | Cr8 | Docker (Colima) | Difference |
|---|---:|---:|---|
| Start the engine | **0.37 s** | 12.4 s | 34 times faster |
| Run a container | **15 ms** | 140 ms | 9 times faster |
| 30 containers at once | **0.12 s** | 1.55 s | 13 times faster |
| Memory with no containers | **322 MB** | 1087 MB | 3.4 times less |
| The same after a minute, when Cr8's machine sleeps | **about 10 MB** | 1087 MB | about 100 times less |
| Processor time when idle, per minute | **0.4 s** | 0.6 s | 1.5 times less |
| New, empty disk | **10 MB** | 2.1 GB | about 200 times less |

**A real project with 11 services:** Kafka, ZooKeeper, PostgreSQL, Elasticsearch, six Python services and a web page. Measured on 28 December, before those changes.

| | Cr8 | Docker (Colima) | Difference |
|---|---:|---:|---|
| Memory | **2.9 GB** | 4.4 GB | 34% less |
| Processor time per minute | **19 s** | 25 s | 24% less |
| Space for its images and build leftovers | **4.5 GB** | 7.7 GB | 42% less |
| Build it from nothing | **86 s** | 131 s | 1.5 times faster |
| Start it the first time | **26 s** | 33 s | 1.3 times faster |
| Start it again | **12 s** | 33 s | 2.8 times faster |
| Download its images | **56 s** | 59 s | 5% faster |

The project was measured once on each, so small differences mean little. Building also depends on the internet. The download was measured again on
1 January 2027, three times each in turns, all images at once, against Docker 29.2.1; the table has the middle result. Cr8 took 127 s on
28 December, before it downloaded images side by side. Now the internet connection (about 35 MB/s) is what limits both.

### Windows against Docker's Windows engine

Both ran the same Windows images.

| | Cr8 | Docker's `dockerd` | Difference |
|---|---:|---:|---|
| `run --rm hello-world` | 8.35 s | 8.42 s | about the same |
| 10 containers at once | 84.5 s | **79.7 s** | 6% slower |
| Processor time of the engine per run | **31 ms** | 125 ms | 4 times less |
| Memory before the tests | **4.4 MB** | 30.4 MB | 6.9 times less |
| Memory after the tests | **8.8 MB** | 29.5 MB | 3.4 times less |
| First download of `nats` | **19.1 s** | 27.8 s | 1.5 times faster |
| Disk space for `hello-world` and `nats` | **672 MB** | 815 MB | 18% less |
| Size of the engine program | **1.7 MB** | 90.5 MB | 53 times smaller |

Starting takes the same time, because nearly all of it is Windows itself. About 5 seconds are Windows preparing the disk of a
new container; for one that already exists, that step takes 0.75 seconds. With 10 at once, Docker was a little faster.

**Docker Desktop** normally runs Linux images on Windows, in a virtual machine. That is different work, so this does not compare speed:
its Linux `hello-world` took 4.5 s, faster than any Windows container here. The difference is in what stays in memory:

| | Cr8 | Docker Desktop | Difference |
|---|---:|---:|---|
| Memory when idle | **1.1 MB** | 268 MB | about 240 times less |
| Memory after a few runs | **2.4 MB** | 2,067 MB | about 860 times less |

### Other things we measured

Cr8 alone, without a comparison:

| | Result |
|---|---:|
| Hot reload: from saving a file to seeing it, with a timer of 200 ms and a small build | 0.36 s |
| Hot reload: watching the 171 files of the project with 11 services every second, for 16 s | 0.1 s of processor time, 13 MB of memory |
| Snapshot of a PostgreSQL database with 918 MB of files and 7,000 changes a second, on an M2 | 0.5 s |
| Going back to that snapshot | 1.5 s |
| PostgreSQL's image on a Mac, stored compressed | 199 MB instead of 498 MB |

The downloads of version 0.1.5, with the engine, the command line, Compose and the window:

| | Linux | Windows | macOS, with its Linux machine |
|---|---:|---:|---:|
| Size | 3.1 MB | 52 MB | 50 MB |

### What made it faster on a Mac

The version of 28 December against that of 29 December 2026, on the same MacBook, each with a new disk, 4 processors and 4 GB:

| | Before | After |
|---|---:|---:|
| Run a container | 39 ms | 15 ms |
| Run a container without a network | 9.0 ms | 8.8 ms |
| 30 containers at once | 0.13 s | 0.12 s |
| Start the engine | 0.51 s | 0.37 s |
| Start the engine and download `alpine` | 5.2 s | 2.5 s |
| Download 5 images at once (PostgreSQL, Redis, Python, nginx, Node.js) | 44 s | 29 s |
| Space for those and `alpine` | 1.03 GB | 0.77 GB |
| Memory with no containers | 390 MB | 322 MB |
| Memory after downloading them | 1.1 GB | 1.0 GB |

What we found, for anyone who builds something similar:

- **Most of a container's start was waiting.** Linux waits for several ticks of its clock whenever a network card or firewall rule comes or
  goes. Three settings of the kernel (`rcu_expedited` and two about `fqs`) end that. Of the 15 ms that are left, about 4 are macOS starting the command itself.
- **Taking a container apart wrote its files to the disk first,** also with `--rm`, where they are deleted right after. Those are not written out any more.
- **The Mac answers no questions about names for about two seconds after the machine starts,** unless they come over TCP. So Cr8 asks that way too.
- **btrfs gives up on compressing a file too early.** `compress-force=zstd:3` made the images 22% smaller than `compress=zstd:1`. Writing them
  took 4.2 s instead of 3.5 s, and reading them took the same.
  This counts for images that are downloaded or built from now on.
- **Images are downloaded side by side,** and each layer is unpacked while it is still arriving.
- **The machine's own system is a compressed disk** that is read as needed, and no longer copied into memory.
- **macOS does not take memory back from a running machine.** After containers had used 1 GB and ended, the Mac still counted all of it, also when Linux
  gave it up in whole pages of 16 KB. Only stopping the machine helps, so that now happens after one minute instead of five, and downloads may
  fill at most 384 MB with files. That limit makes large downloads about 15% slower than they could be, but halves the memory they leave behind.

### What is tested

| | Tests | Run |
|---|---|---|
| Linux engine with real containers: networks, volumes, builds, compose, hot reload, restarts, GitHub, snapshots, updates, devices | about 450 checks | on every change to it |
| Rust code | 79 tests on Linux, 69 on Windows, 55 on macOS | on every change |
| Windows engine with real containers: the command line, volumes, compose, hot reload | 34 checks | on every change to it |
| The window, against sample data | 130 checks on macOS, a few less on the others | on every change to it |
| Real images on Linux: nginx, Postgres, Redis, Python, Debian, hello-world | 16 checks | by hand |
| The window against the real Windows engine | 20 checks | by hand |
| The engine on a Mac: ports, shared folders, volumes, snapshots, builds, compose, sleep, protections | 48 checks | by hand |

**Not tested with real hardware yet:** USB devices and graphics cards. The checks use stand-ins for them.
Not tested on Windows yet: recovery after a crash, interactive terminals and UDP traffic.
Known there: `cr8 stats` always shows 0 for the network. On macOS, the automatic checks build the Linux machine but cannot start it.

## Contributing

Each system has its own folder, so you can work on one without the others: `linux/`, `windows/` and `macos/`, plus `shared/`
and `window/` for what all of them use. [CONTRIBUTING.md](CONTRIBUTING.md) says how to build, test and send changes.
Pull requests go to the branch `dev`; `main` is always the newest release.
Report security problems [in private](SECURITY.md).

## License

The code is under the [Apache License 2.0](LICENSE). The name Cr8™ and the logo are not: see [TRADEMARK.md](TRADEMARK.md).
If you publish your own version, give it another name and logo.
The window uses Qt under the LGPL 3; its license is in [window/qt-license](window/qt-license).
The icons of the three systems come from [Devicon](https://github.com/devicons/devicon) under the [MIT License](docs/icons/LICENSE); the logos belong to their owners.
Cr8 is not made by or connected to Docker, Inc., Apple, Microsoft or the Linux Foundation.
