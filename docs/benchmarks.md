---
title: Benchmarks
search_title: Cr8 vs Docker benchmarks
description: Compare measured container startup times, memory use and other results on Linux, macOS and Windows. See the hardware and test conditions.
lead: Measured in December 2026, on computers in normal use. Your numbers will differ.
---
* toc
{:toc}

## Linux

A laptop with CachyOS, against Docker 29.10.2. Both ran the same images through the same `docker` command. Times are medians.

| | Cr8 | Docker |
|---|---|---|
| Run `hello-world` | 38 ms | 333 ms |
| The same without a network | 21 ms | 304 ms |
| 30 runs, one after the other | 0.27 s | 3.4 s |
| Memory of the idle engine | 3 MB | 57 MB |
| Highest memory during the tests | 20 MB | 383 MB |

## macOS

A MacBook with an M2 and 8 GB of memory, against Docker's engine in Colima 0.10.1. Docker Desktop was not measured. Both had 4 processors and 4 GB.

| | Cr8 | Docker in Colima |
|---|---|---|
| Start the engine | 0.37 s | 12.4 s |
| Run a container | 15 ms | 140 ms |
| 30 containers at once | 0.12 s | 1.55 s |
| Memory with no containers | 322 MB, and about 10 MB after a minute | 1087 MB |
| New, empty disk | 10 MB | 2.1 GB |

### A project with 11 services

Kafka, ZooKeeper, PostgreSQL, Elasticsearch, six Python services and a web page. Measured once on each, and the download three times, so small differences mean little.

| | Cr8 | Docker in Colima |
|---|---|---|
| Memory | 2.9 GB | 4.4 GB |
| Build it from nothing | 86 s | 131 s |
| Start it again | 12 s | 33 s |
| Download its images | 56 s | 59 s |

Downloading takes about the same time: the internet connection is what limits both.

## Windows

A PC with Windows 11 Pro, against Docker's engine for Windows images.

| | Cr8 | Docker |
|---|---|---|
| Run `hello-world` | 8.35 s | 8.42 s |
| 10 containers at once | 84.5 s | **79.7 s** |
| Memory before the tests | 4.4 MB | 30.4 MB |
| Size of the engine program | 1.7 MB | 90.5 MB |

Starting takes about the same time, because nearly all of it is Windows itself.

The [reference](reference.html#tests-and-benchmarks) has more measurements, and what made Cr8 faster.
