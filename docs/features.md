---
title: Features
search_title: Container management features
description: Explore Cr8 hot reload, volume snapshots, network tools, image updates and disk cleanup for local container projects.
lead: Problems people often report with Docker and Docker Desktop, and what Cr8 does about them.
---
* toc
{:toc}

## Disk and memory

| The problem | What Cr8 does |
|---|---|
| The disk fills up, and it is hard to find out what may go | `cr8 clean` shows everything with its size and when it was last used, and asks before it deletes |
| On a Mac, deleting images does not make the disk file smaller | The space goes back to the Mac. A new disk takes 10 MB, not 2.1 GB |
| Build leftovers and logs pile up | Leftovers go after a week without use. Logs stop at about 20 MB per container |
| Memory is used even when nothing runs | The idle engine takes 3 MB on Linux. On a Mac, the Linux machine sleeps after a minute, and about 10 MB are left |

## Development

| The problem | What Cr8 does |
|---|---|
| Changes are missed, or other services restart too | [Hot reload](guide.html#hot-reload) compares the files themselves, and replaces only the service that changed |
| Small images have no shell to look around with | `cr8 shell NAME` opens one [beside the container](guide.html#a-shell-for-every-container), with tools |
| A container starts slowly, and you cannot see why | `cr8 why NAME` shows where the time goes |
| Files made by a container belong to root | On Linux, one tick makes them yours |
| To change a port or variable, the container has to be made again | Select it and press Change. What was saved inside stays |

## Networks

![The Networks page in Cr8, with the addresses and containers of each network](shots/networks.png)

| The problem | What Cr8 does |
|---|---|
| Containers cannot reach each other, and all you see is "connection refused" | Check tries the connection from inside the container, and says what is in the way |
| A network has the same addresses as your VPN | The window warns, and gives it others with one click |
| Published ports are open to the whole network, and nobody notices | The window lists every port with who can reach it, and closes one with one click |
| A port is taken, and nobody says by what | `cr8 doctor 5432` tells you |
| Two projects want the same port | [Names in the browser](guide.html#names-in-the-browser) need no published ports |

## Devices

| The problem | What Cr8 does |
|---|---|
| USB devices vanish when they are plugged in again, and belong to one container | Cr8 [shares a device](reference.html#usb-and-other-devices) among several containers, also while they run |
| Graphics cards need a toolkit of their own | On Linux, `--gpus` [works without setup](reference.html#graphics-cards) for AMD, Intel and NVIDIA |

## Your data

| The problem | What Cr8 does |
|---|---|
| There is no way back from a bad update | `cr8 upgrade NAME` [goes back by itself](guide.html#updates) when the new image does not run well |
| Volumes have no backups of their own | `cr8 backup on FOLDER` [saves them every day](guide.html#backups) |
| Volumes cannot be renamed | `cr8 volume rename A B`, instantly |

## Not there yet

- Linux images do not run on Windows Pro and Server, and the engine there cannot build images.
- There is no Swarm, no `buildx` and no plugins.
- Graphics cards work on Linux only. USB devices work on Linux, and on a Mac only those with a serial port.
- Images for a different processor cannot be built.

The full lists: [command line](reference.html#command-line-limits), [Windows](reference.html#windows-limits), [Linux](reference.html#linux-limits), [macOS](reference.html#macos-limits).
