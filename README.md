# BetterDocker

A small replacement for Docker Desktop, written in Rust, with a native Qt window. No account, no WSL, and no virtual machine
except on a Mac, which cannot run Linux programs without one.

- **Linux:** runs Linux images directly on the Linux kernel, with its own engine.
- **Windows:** runs Windows images directly on the Windows kernel, also with its own engine.
- **macOS:** runs Linux images with the engine from Linux. It works inside a small Linux machine that is part of BetterDocker,
  starts in about half a second and needs nothing else: no Docker Desktop, OrbStack or Colima.

None of them uses Docker's engine, containerd or runc. Linux images do not run on Windows: they need a Linux kernel.

In our tests on Linux, a container starts in 38 ms instead of Docker's 333 ms, and the idle engine uses 3 MB instead of 57 MB.
On a Mac, a project with 11 services uses 2.9 GB instead of 4.4 GB. See [Tests and benchmarks](#tests-and-benchmarks).

## Install

Download the newest version for [Linux](https://github.com/Admin-or-Admin/BetterDocker/releases?q=linux-v), [Windows](https://github.com/Admin-or-Admin/BetterDocker/releases?q=windows-v) or [macOS](https://github.com/Admin-or-Admin/BetterDocker/releases?q=macos-v) and unpack it.

| System | Then | It needs |
|---|---|---|
| Linux | `./bd install` | a 64-bit Intel or AMD processor, systemd, kernel 5.12 or newer with version 2 control groups (the default since about 2021), and `ip`, `iptables` and `curl`. The window needs Qt 6.8 or newer: `qt6-base` on Arch, `qt6-qtbase` on Fedora, `libqt6widgets6` and `libqt6network6` on Debian 13 |
| Windows | `.\bd.exe install` | one restart, to turn on Windows' Containers feature |
| macOS | `xattr -dr com.apple.quarantine .` and then `./bd install` | an Apple processor and macOS 13 or newer |

The downloads are not signed yet. That is why macOS needs the `xattr` command, and why Windows may show a warning first.

On Linux and Windows, `bd install` asks for admin rights: through the Windows prompt, or on Linux through `pkexec`, or `sudo` where that is missing.
Run it as yourself, because the user who runs it is the one who may use BetterDocker. Add `--data D:\Containers` to choose
where images and volumes go, and `--temp FOLDER` for downloads.

`bd install` also downloads two command line programs, `docker` and Compose, and checks their checksums. They only send requests to
the engine. On a Mac that is nearly all it does: there is no service to set up and no password to give.

If Docker is also installed on your Linux computer, both run next to each other. Each has its own containers, images and
volumes. To see and control Docker's instead: `bd install --attach /var/run/docker.sock`. To go back: `bd install`.

To build it yourself, see [CONTRIBUTING.md](CONTRIBUTING.md#build-and-run).

## Use

`bd` opens the window, a Qt program that looks like the rest of your desktop. Every docker command works as `bd ...`, for example `bd ps` or `bd compose up -d`.
`bd help` lists the extra commands. The window and the command line always show the same engine.

| Command | What it does |
|---|---|
| `bd why NAME` | shows where a container's startup time goes |
| `bd clean` | shows where everything is and what can be deleted, then asks; `--volumes` and `--all-images` show more, `--unused-for 30d` only what was not used for that long |
| `bd volume rename A B` | renames a volume, instantly |
| `bd settings` | on a Mac: where things are kept, and how much containers may use |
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
    docker context create betterdocker --docker host=unix://$HOME/.betterdocker.sock   # macOS

## Where things are kept (macOS)

The window has these under Settings, and the command line under `bd settings`:

    bd settings storage /Volumes/SSD/BetterDocker    # moves images, containers and volumes there
    bd settings temp /Volumes/SSD/temp               # downloads and builds
    bd settings memory 4g
    bd settings cpus 4
    bd settings sleep 5                              # minutes with nothing to do before it stops; "off" never stops
    bd settings tidy 7                               # days before unused leftovers of builds go; "off" keeps them

- A move to another drive copies first and checks the copy. The original is deleted only after the engine runs from the new place.
  Other files in those folders are never touched.
- If the drive is not connected, BetterDocker says so. It never starts empty in its place, unless you ask with `--new`.
- The drive must have the format APFS or Mac OS Extended.
- Without a choice of your own it is all in `~/Library/Application Support/BetterDocker`.
- Everything is in one file, `betterdocker.img`. It grows as needed and shrinks again a few seconds after something is deleted.
  Finder shows the size it may grow to; `bd settings` shows what it really takes.

## Disk space (macOS)

What happens by itself:

- Images are stored compressed. PostgreSQL's takes 267 MB instead of 525 MB. Volumes are not, because that made databases less than half as fast.
- Deleted data gives its space back to the Mac.
- Temporary files go when a download or build ends. What a crash leaves behind goes at the next start.
- The build cache, and images that lost their name to a newer build, go when nothing used them for a week.
- A container's log keeps at most about 20 MB.

It never deletes containers, volumes or images with a name by itself. For those, use Free up space in the window, or `bd clean`. It separates
what can be downloaded or built again from what may hold something of yours, and nothing goes before you say yes.
Do not delete files in BetterDocker's folder by hand.

To remove BetterDocker: `bd uninstall` stops it and deletes its settings and tools, but keeps your images and volumes and says where they are.
`bd uninstall --data` deletes those too. Then delete the program.

## Coming from Colima or Docker Desktop (macOS)

BetterDocker starts empty and does not touch what the other one has. Compose files work as they are: `bd compose up -d`.
Stop the other one first if both would publish the same ports. To take a volume along:

    bd settings engine auto                          # with the other engine running
    bd volume export NAME NAME.tar.gz
    bd settings engine own
    bd volume import NAME NAME.tar.gz

## If something goes wrong (macOS)

- `bd doctor` looks for problems, `bd doctor 8080` says what uses a port.
- `bd engine stop` stops everything; the next command starts it again.
- A large project can need more than the usual quarter of the Mac's memory (at least 2 GB): `bd settings memory 4g`.
- The logs are `service.log` and `machine.log` in `~/Library/Application Support/BetterDocker`.
- After an update, run `bd engine stop` and `pkill -f "bd daemon"`, so that the new version starts.

To use another engine: `bd settings engine auto` follows Docker Desktop, OrbStack or Colima, whichever runs. `bd settings engine own` goes back.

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

## macOS limits

- The Linux limits count here too.
- Images for Intel run through Apple's Rosetta, if that is installed (`softwareupdate --install-rosetta`).
- Containers can use folders in `/Users`, `/Volumes` and `/private` (so also `/tmp`). `bd settings folders` changes that.
- `host.docker.internal` reaches programs on the Mac that listen on every address, not those that only listen on 127.0.0.1.
- `bd build --ssh` does not work, and a container does not see the real address of whoever connects.
- It has only been tried on Apple processors. Intel Macs need `bd settings engine auto` and another engine.

## How it works

`bd daemon` is a background service that owns a local pipe or socket. On Windows the engine is part of that service: it
downloads images from the registry itself and starts containers through Windows' own container functions. On Linux it is
too: it stacks image layers with the kernel's overlay file system, and separates containers with namespaces and control
groups. When a container is created, the service adds a one-second health check for the startup phase, unless you set your own. Docker's default first check comes after
30 seconds, and everything that depends on the container waits for it.

On a Mac the service starts a small Linux machine (Alpine's kernel and a few megabytes of programs) through Apple's
Virtualization framework, and the engine runs in there. The two talk over a direct line between machine and Mac, not over the network.
About half a minute after containers stop needing memory, most of it goes back to macOS. With no container running and nothing connected
for five minutes, the machine stops, and the next command starts it. When a shared file changes on the Mac, the service tells Linux, so programs that
reload by themselves notice.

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

### macOS against Docker in Colima

A MacBook with an M2 and 8 GB of memory, on 28 December 2026. "Docker" is Docker's own engine in Colima 0.10.1. Docker Desktop
was not measured. Both had 4 processors, 4 GB and a new, empty disk. Memory is what macOS counts for the whole Linux machine.

| | BetterDocker | Docker (Colima) |
|---|---:|---:|
| Start the engine | 0.5 s | 12.4 s |
| Run a container | 39 ms | 140 ms |
| 30 containers at once | 0.12 s | 1.55 s |
| Memory with no containers | 425 MB, and about 10 MB once it sleeps after 5 minutes | 1087 MB |
| Processor time when idle, per minute | 0.4 s | 0.6 s |
| New, empty disk | 11 MB | 2.1 GB |

A real project with 11 services (Kafka, ZooKeeper, PostgreSQL, Elasticsearch, six Python services and a web page):

| | BetterDocker | Docker (Colima) |
|---|---:|---:|
| Memory | 2.9 GB | 4.4 GB |
| Processor time per minute | 19 s | 25 s |
| Space for its images and build leftovers | 4.5 GB | 7.7 GB |
| Build it from nothing | 86 s | 131 s |
| Start it the first time | 26 s | 33 s |
| Start it again | 12 s | 33 s |
| Download its images | 127 s | 71 s |

The project was measured once on each, so small differences mean little. Building and downloading also depend on the internet:
earlier downloads with BetterDocker took 88 to 99 s, which is still slower than Docker.

### What is tested

| | Tests | Run |
|---|---|---|
| Linux engine with real containers: networks, volumes, builds, compose, restarts | 203 checks | on every change to it |
| Rust code | 29 tests on Linux, 22 on Windows, 17 on macOS | on every change |
| The window, against sample data | 26 checks on each system, 29 on macOS | on every change to it |
| Real images on Linux: nginx, Postgres, Redis, Python, Debian, hello-world | 16 checks | by hand |
| The window against the real Windows engine | 20 checks | by hand |
| The engine on a Mac: ports, shared folders, volumes, builds, compose, sleep | 29 checks | by hand |

Not tested on Windows yet: installing and removing the service, recovery after a crash, interactive terminals and UDP traffic.
Known there: `bd stats` always shows 0 for the network. On macOS, the automatic checks build the Linux machine but cannot start it.

## Contributing

Each system has its own folder, so you can work on one without the others: `linux/`, `windows/` and `macos/`, plus `shared/`
and `window/` for what all of them use. [CONTRIBUTING.md](CONTRIBUTING.md) says how to build, test and send changes.
Report security problems [in private](SECURITY.md).

## License

[Apache License 2.0](LICENSE). The window uses Qt under the LGPL 3; its license is in [window/qt-license](window/qt-license).
BetterDocker is not made by or connected to Docker, Inc.
