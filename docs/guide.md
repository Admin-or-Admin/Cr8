---
title: Guide
search_title: Guide to running containers and Compose projects
description: Learn how to build from GitHub, reload services, name containers, back up data and roll back updates with Cr8.
lead: The parts of Cr8 that you may not know from Docker. Most of it is in the window as well.
---
* toc
{:toc}

## Hot reload

Run this in the folder of your compose file:

    cr8 compose watch -d --page 3000

Every service with a `build:` is now built again when its files change. The old container runs until the new image is ready, and keeps running if the build fails. With `--page`, the page in your browser reloads too.

    cr8 compose watch -d --every 5s      # your own timer
    cr8 compose watch --status           # what happened last
    cr8 compose watch --stop

On Windows Pro and Server, only the watch actions without a build work.

## GitHub repositories

    cr8 github login
    cr8 github run me/shop

This clones the repository, builds it and starts it. Running it again gets what is new. Only run what you trust: a compose file can ask for folders of your computer.

If the project has no Dockerfile, Cr8 writes one for Node.js, Python, Go, Rust, PHP, Java and plain web pages. If the program uses PostgreSQL, MySQL, MongoDB or Redis, one starts beside it. To get these files for a project of your own:

    cr8 init --print                     # only show them
    cr8 init                             # show them, ask, and write them

## Names in the browser

    cr8 names on

The service `web` of the project `shop` is now at `http://web.shop.localhost`, without a published port. `cr8 names` lists every address. If Cr8 picks the wrong port in the container, set the label `cr8.port=3000`.

It works for web programs and only on this computer. There is no HTTPS yet.

## Snapshots

Save how a database is before you try something:

    cr8 snapshot save shop-db-1 before the migration
    cr8 snapshot restore shop-db-1

Containers that use the volume are paused while it is saved, and restarted when you go back. The state just before going back is saved too, so you can undo that.

A snapshot is on the same disk as the volume, so it is no backup. Snapshots do not work with Windows containers yet.

## Backups

    cr8 backup on /Volumes/Backup --every 1d --keep 7
    cr8 backup now
    cr8 backup restore shop_pgdata

Cr8 saves every volume with a name into that folder, and deletes the oldest backups. Each is a plain `.tar.gz` that any program can open. They are not encrypted.

## Updates

    cr8 upgrade                          # what has a newer image
    cr8 upgrade web                      # change over to it
    cr8 upgrade --undo web               # go back

The container keeps its name, settings, networks and volumes. Cr8 takes a snapshot of its volumes first. If the container ends in the first 5 seconds or its health check fails, the old image, files and volumes come back by themselves.

What a container saved inside itself, outside of volumes, is not taken along to the new image. This does not work for Windows containers yet.

## A shell for every container

    cr8 shell web

If the image has no shell, one opens in a second container beside it. It sees the processes and network of the first, whose files are in `/proc/1/root`. For more tools, choose the image yourself:

    cr8 debug --image nicolaka/netshoot web

## Free up space

    cr8 clean
    cr8 clean --unused-for 30d

This lists what can be deleted, with its size, and asks first. `--volumes` and `--all-images` show more.

## Other tools

Editors and other programs that speak to Docker can connect to Cr8:

    docker context create cr8 --docker host=unix:///run/cr8.sock     # Linux
    docker context create cr8 --docker host=unix://$HOME/.cr8.sock   # macOS
    docker context create cr8 --docker host=npipe:////./pipe/cr8     # Windows

AI tools can use it over MCP. They can also delete things that way, so keep their confirmation prompts on:

    claude mcp add cr8 -- cr8 mcp

## When something goes wrong

    cr8 doctor                           # looks for problems
    cr8 doctor 8080                      # what uses this port
    cr8 why web                          # why a container starts slowly

If a large project runs out of memory on a Mac or Windows Home, give it more: `cr8 settings memory 4g`.

The [reference](reference.html) has every detail.
