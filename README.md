# BetterDocker

A small replacement for Docker Desktop, written in Rust. No virtual machine, no WSL, no account.

- On Windows it runs Windows images directly on the Windows kernel, with its own engine.
- On Linux it runs Linux images directly on the Linux kernel, also with its own engine.
  Neither uses Docker's engine, containerd or runc.
- On macOS it has no engine of its own. It connects to the one that is running: Docker Desktop, OrbStack or Colima.
  When you stop that one and start another, it follows.

Linux images do not run on Windows: they need a Linux kernel.

## Install

Building needs Rust, CMake, a C++ compiler and Qt 6.8 or newer (on Arch `qt6-base`, on Fedora `qt6-qtbase-devel`,
on Debian 13 `qt6-base-dev`, on macOS `brew install qt cmake`):

    cargo build --release
    cmake -S ui -B target/ui                       # on Windows add -DCMAKE_PREFIX_PATH=C:\Qt\6.8.0\msvc2022_64
    cmake --build target/ui --config Release
    target/release/bd install                      # add --data D:\Containers to choose the drive

It asks for admin rights: through the Windows prompt, or on Linux through `pkexec`, or `sudo` where that is missing.
Run it as yourself, because the user who runs it is the one who may use BetterDocker.
Windows needs one restart to turn on its Containers feature. On Linux it needs systemd, a 64-bit Intel or AMD processor,
kernel 5.12 or newer with version 2 control groups (the default since about 2021), and the programs `ip`, `iptables` and `curl`.
On macOS there is nothing to install: run `target/release/bd`. It uses the `docker`, Compose and buildx you have,
also those from Homebrew (`brew install docker docker-compose docker-buildx`). Volumes are inside the engine's virtual
machine there, so renaming one copies it, checks the copy and then deletes the old one. That takes time and space for large volumes.
Without the two cmake lines you get only the command line, which needs no Qt.
The installer downloads two command line programs, `docker` and Compose, and checks their checksums. They only send requests to the engine.

If Docker is also installed on your Linux computer, both run next to each other. Each has its own containers, images and
volumes. To see and control Docker's instead: `bd install --attach /var/run/docker.sock`. To go back: `bd install`.

## Use

`bd` opens the window, a Qt program that looks like the rest of your desktop. Every docker command works as `bd ...`, for example `bd ps` or `bd compose up -d`.
`bd help` lists the extra commands. The window and the command line always show the same engine.

| Command | What it does |
|---|---|
| `bd why NAME` | shows where a container's startup time goes |
| `bd clean` | previews what can be deleted, then asks; `--unused-for 30d` only lists what was not used for that long |
| `bd volume rename A B` | renames a volume, instantly except on macOS |
| `bd doctor 5432` | says what is using or blocking a port |

With BetterDocker's own engine, so not when it controls another one:

- The window can change a container's ports, folders, variables and restarts: select it and press Change. The container
  keeps its name and what was saved inside. When the compose file it came from changes, that file counts again.
- The window shows when an image was last used, and can tick what was not used for a week, a month or three months.
- `--label betterdocker.restart-unhealthy=true` restarts a container whose health check keeps failing.
  The label `autoheal=true` works too.

On Linux also:

- `--label betterdocker.own-files=true`: files the container makes in shared folders belong to that folder's
  owner, so to you. Leave it off for images that ask for a `PUID`, because they already do this themselves.
- `host.docker.internal` leads to your computer without any setup. It reaches programs that listen on every address,
  not those that only listen on 127.0.0.1.
- A container sees the real address of whoever connects to its published ports.
- `bd build --secret id=token,src=FILE --ssh default` works with `RUN --mount=type=secret` and `type=ssh`.

Both labels are ticks in the window as well, and work in compose files under `labels:`.

Editors and other tools that use plain `docker` can connect through a context:

    docker context create betterdocker --docker host=npipe:////./pipe/betterdocker     # Windows
    docker context create betterdocker --docker host=unix:///run/betterdocker.sock     # Linux

## AI tools (MCP)

    claude mcp add betterdocker -- bd mcp

Tools: `overview`, `logs`, `why_slow`, `start_and_wait`, `docker`, `disk`, `port`. The `docker` tool can run any
docker command, including deleting things, so keep your AI tool's confirmation prompts on.

## Windows limits

The Windows engine speaks Docker's API, so `docker`, Compose, the window and the AI tools use it unchanged. It cannot do this yet:

- build or commit images, or import them from a file
- `docker cp`
- UDP ports limited to one address
- pause containers: Windows can only do that with virtual machines
- share the load between several copies of a compose service: its name leads to the first one
- make extra networks. In compose files, use the existing one:

      networks:
        default:
          name: nat
          external: true

An image must be made for your Windows version or a compatible older one.

## Linux limits

- Images you load, save or push may get a new id, because layers are packed again.
- Images are built by the engine itself, not by BuildKit. Dockerfiles with several stages, heredocs and
  `RUN --mount=type=cache|bind|tmpfs|secret|ssh` work. `buildx`, images for other processors and build secrets in compose files do not.
  Docker's command line prints a note about a "legacy builder" on every build; you can ignore it.
- Networks are bridges with IPv4 inside. No overlay, macvlan or IPv6 networks. Published ports do listen on IPv6.
- Connections through localhost to a published port come from the network's gateway, as with Docker.
- No GPUs, plugins, Swarm, or `exec --privileged`. AppArmor and SELinux profiles are not applied; containers are held
  in by namespaces, dropped rights, a system call filter and hidden kernel files.
- Stopping the service stops the containers. Those with a restart policy come back with it.

## How it works

`bd daemon` is a background service that owns a local pipe or socket. On Windows the engine is part of that service: it
downloads images from the registry itself and starts containers through Windows' own container functions. On Linux it is
too: it stacks image layers with the kernel's overlay file system, and separates containers with namespaces and control
groups. When a container is created, the service adds a one-second health check for the startup phase, unless you set your own. Docker's default first check comes after
30 seconds, and everything that depends on the container waits for it.

Whoever can use BetterDocker can control the engine, which equals admin rights on that computer. Only the user who
installed it, and admins, can connect.

## Test

    cargo test
    ctest --test-dir target/ui -C Release          # the whole window, against sample data; needs no Docker
    bash tests/linux.sh ~/.cache/bd-test           # the Linux engine for real, no root needed
