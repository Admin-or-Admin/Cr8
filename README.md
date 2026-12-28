# BetterDocker

A small replacement for Docker Desktop, written in Rust, with a native Qt window. No virtual machine, no WSL, no account.

- **Linux:** runs Linux images directly on the Linux kernel, with its own engine.
- **Windows:** runs Windows images directly on the Windows kernel, also with its own engine.
  Neither uses Docker's engine, containerd or runc.
- **macOS:** has no engine of its own. It connects to the one that is running: Docker Desktop, OrbStack or Colima.
  When you stop that one and start another, it follows.

Linux images do not run on Windows: they need a Linux kernel.

In our tests on Linux, a container starts in 38 ms instead of Docker's 333 ms, and the idle engine uses 3 MB instead of 57 MB.
See [Tests and benchmarks](#tests-and-benchmarks).

## Install

Download the newest version for [Linux](https://github.com/Admin-or-Admin/BetterDocker/releases?q=linux-v), [Windows](https://github.com/Admin-or-Admin/BetterDocker/releases?q=windows-v) or [macOS](https://github.com/Admin-or-Admin/BetterDocker/releases?q=macos-v) and unpack it.

| System | Then | It needs |
|---|---|---|
| Linux | `./bd install` | a 64-bit Intel or AMD processor, systemd, kernel 5.12 or newer with version 2 control groups (the default since about 2021), and `ip`, `iptables` and `curl`. The window needs Qt 6.8 or newer: `qt6-base` on Arch, `qt6-qtbase` on Fedora, `libqt6widgets6` and `libqt6network6` on Debian 13 |
| Windows | `.\bd.exe install` | one restart, to turn on Windows' Containers feature |
| macOS | `xattr -dr com.apple.quarantine .` and then `./bd` | an Apple processor, and Docker Desktop, OrbStack or Colima. Nothing is installed |

The downloads are not signed yet. That is why macOS needs the `xattr` command, and why Windows may show a warning first.

`bd install` asks for admin rights: through the Windows prompt, or on Linux through `pkexec`, or `sudo` where that is missing.
Run it as yourself, because the user who runs it is the one who may use BetterDocker. Add `--data D:\Containers` to choose
where images and volumes go. It downloads two command line programs, `docker` and Compose, and checks their checksums.
They only send requests to the engine.

On macOS, `bd` uses the `docker`, Compose and buildx you have, also those from Homebrew
(`brew install docker docker-compose docker-buildx`). Volumes are inside the engine's virtual machine there, so renaming one
copies it, checks the copy and then deletes the old one. That takes time and space for large volumes.

If Docker is also installed on your Linux computer, both run next to each other. Each has its own containers, images and
volumes. To see and control Docker's instead: `bd install --attach /var/run/docker.sock`. To go back: `bd install`.

To build it yourself, see [CONTRIBUTING.md](CONTRIBUTING.md#build-and-run).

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

## Tests and benchmarks

Measured in December 2026. Times are medians. Your numbers will differ; the machines were in normal use, not lab computers.

### Linux against Docker

A laptop with CachyOS, kernel 7.3.9 and Docker 29.10.2. Both ran the same images through the same `docker` command.

| | BetterDocker | Docker |
|---|---:|---:|
| `run --rm hello-world` | 38 ms | 333 ms |
| the same without a network | 21 ms | 304 ms |
| 30 runs, one after the other | 0.27 s | 3.4 s |
| Processor time of the engine per run | 10 ms | 159 ms |
| Memory of the idle engine | 3 MB | 57 MB |
| Highest memory during the tests | 20 MB | 383 MB |
| First download of `hello-world` | 1.3 s | 2.3 s |
| Pulling it again | 0.6 s | 1.3 s |

`bd` answers the most common commands itself, which is faster than going through Docker's client: `bd ps` takes 1.6 ms instead
of 9.8 ms, and `bd run` 29 ms instead of 42 ms. A download through a published port reached about 8 GB/s.

### Windows against Docker's Windows engine

A PC with Windows 11 Pro (build 26300) and Docker 29.10.2. Both ran the same Windows image.

| | BetterDocker | Docker's `dockerd` |
|---|---:|---:|
| `run --rm hello-world` | 8.35 s | 8.42 s |
| 10 containers at once | 84.5 s | **79.7 s** |
| Processor time of the engine per run | 31 ms | 125 ms |
| Memory before the tests | 4.4 MB | 30.4 MB |
| Memory after the tests | 8.8 MB | 29.5 MB |
| First download of `nats` | 19.1 s | 27.8 s |
| Disk space for `hello-world` and `nats` | 672 MB | 815 MB |
| Size of the engine program | 1.7 MB | 90.5 MB |

Starting takes the same time, because nearly all of it is Windows itself. About 5 seconds are Windows preparing the disk of a
new container; for one that already exists, that step takes 0.75 seconds. With 10 at once, Docker was a little faster.

Docker Desktop normally runs Linux images on Windows, in a virtual machine. That is different work, so these are not a
comparison of speed: its Linux `hello-world` took 4.5 s, faster than any Windows container here. The difference is in what
stays in memory: 268 MB when idle and 2,067 MB after a few runs, against 1.1 MB and 2.4 MB in the same test.

There are no measurements for macOS, because the engine there is not ours.

### What is tested

| | Tests | Run |
|---|---|---|
| Linux engine with real containers: networks, volumes, builds, compose, restarts | 203 checks | on every change to it |
| Rust code | 29 tests on Linux, 22 on Windows | on every change |
| The window, against sample data | 25 checks on each system | on every change to it |
| Real images on Linux: nginx, Postgres, Redis, Python, Debian, hello-world | 16 checks | by hand |
| The window against the real Windows engine | 20 checks | by hand |

Not tested on Windows yet: installing and removing the service, recovery after a crash, interactive terminals and UDP traffic.
Known there: `bd stats` always shows 0 for the network. On macOS, only the code and the window are tested, not a running engine.

## Contributing

Each system has its own folder, so you can work on one without the others: `linux/`, `windows/` and `macos/`, plus `shared/`
and `window/` for what all of them use. [CONTRIBUTING.md](CONTRIBUTING.md) says how to build, test and send changes.
Report security problems [in private](SECURITY.md).

## License

[Apache License 2.0](LICENSE). The window uses Qt under the LGPL 3; its license is in [window/qt-license](window/qt-license).
BetterDocker is not made by or connected to Docker, Inc.
