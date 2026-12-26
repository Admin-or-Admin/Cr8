# BetterDocker

A small replacement for Docker Desktop, written in Rust. No virtual machine, no WSL, no account.

- On Windows it runs Windows images directly on the Windows kernel, with its own engine. Docker's engine is not used.
- On Linux it runs Linux containers. If a Docker engine is already running, BetterDocker uses it with everything in it.

Linux images do not run on Windows: they need a Linux kernel.

## Install

Build with `cargo build --release`, then:

    target/release/bd install                      # add --data D:\Containers to choose the drive

Windows asks for admin rights and needs one restart to turn on its Containers feature.
The installer downloads Docker's command line and Compose, plus Docker's engine on Linux, and checks their checksums.

## Use

`bd` opens the window. Every docker command works as `bd ...`, for example `bd ps` or `bd compose up -d`.
`bd help` lists the extra commands. The window and the command line always show the same engine.

| Command | What it does |
|---|---|
| `bd why NAME` | shows where a container's startup time goes |
| `bd clean` | previews what can be deleted, then asks |
| `bd volume rename A B` | renames a volume instantly |
| `bd doctor 5432` | says what is using or blocking a port |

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
- make extra networks. In compose files, use the existing one:

      networks:
        default:
          name: nat
          external: true

An image must be made for your Windows version or a compatible older one.

## How it works

`bd daemon` is a background service that owns a local pipe or socket. On Windows the engine is part of that service. It
downloads images from the registry itself and starts containers through Windows' own container functions. On Linux, the
first request starts Docker's engine, and after 5 minutes with nothing running it stops again (`--idle`). When a container is created, the service adds
a one-second health check for the startup phase, unless you set your own. Docker's default first check comes after
30 seconds, and everything that depends on the container waits for it.

Whoever can use BetterDocker can control the engine, which equals admin rights on that computer. Only the user who
installed it, and admins, can connect.

## Test

    cargo test
    bash tests/linux.sh ~/.cache/bd-test           # real engine, no root needed
