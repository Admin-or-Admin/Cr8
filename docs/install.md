---
title: Install
search_title: Install Cr8 on Linux, Windows or macOS
description: Download Cr8, check operating system requirements and use the installation commands to start your first container or Compose project.
lead: Download one file, unpack it and run one command.
---
* toc
{:toc}

## Download

Get the file for your system from the newest release, and unpack it. Then open a terminal in the unpacked folder.

[Open the newest release]({{ site.repo }}/releases/latest){:.button}

The downloads are not signed yet, so Windows may show a warning, and macOS needs one more command.

## Linux

    ./cr8 install

You need:

- a 64-bit Intel or AMD processor
- systemd, and kernel 5.12 or newer with version 2 control groups
- `ip`, `iptables` and `curl`
- Qt 6.8 or newer for the window: `qt6-base` on Arch, `qt6-qtbase` on Fedora, `libqt6widgets6` and `libqt6network6` on Debian 13

Run it as yourself, not as root. It asks for admin rights when it needs them.

## macOS

    xattr -dr com.apple.quarantine .
    ./cr8 install

You need an Apple processor and macOS 13 or newer. The first command tells macOS to allow the unsigned download.

## Windows

    .\cr8.exe install

It needs one restart, to turn on the Containers feature of Windows. Windows Home needs its Virtual Machine Platform instead, and virtualization turned on in the BIOS.

Windows Pro and Server run Windows images. Windows Home runs Linux images.

## Your first container

This works wherever Cr8 runs Linux images:

    cr8 run -it alpine sh

For a project with a compose file, go to its folder:

    cr8 compose up -d

`cr8` alone opens the window.

## If you already have Docker

On Linux, both run next to each other, each with its own containers, images and volumes. To control Docker's engine from the Cr8 window instead:

    cr8 install --attach /var/run/docker.sock

On a Mac, Cr8 starts empty and does not touch what Docker Desktop, OrbStack or Colima have. To take a volume along, with the other engine running:

    cr8 settings engine auto
    cr8 volume export NAME NAME.tar.gz
    cr8 settings engine own
    cr8 volume import NAME NAME.tar.gz

## Remove it

    cr8 uninstall

This keeps your images and volumes, and says where they are. `cr8 uninstall --data` deletes those too.
