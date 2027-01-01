---
title: FAQ
search_title: Container compatibility and installation FAQ
description: Find answers about Cr8 licensing, Docker compatibility, Compose files, system requirements, virtual machines and unsigned downloads.
lead: Short answers to common questions.
---
<details open><summary>Is Cr8 based on Docker?</summary><p>No. The engine, the command line and Compose are written from scratch in Rust. It runs the same images and understands the same commands.</p></details>
<details><summary>What does it cost?</summary><p>Nothing, also for companies. There is no account.</p></details>
<details><summary>Do my compose files work?</summary><p>Yes, as they are. Profiles, <code>extends</code>, <code>include</code>, health conditions, secrets and configs all work. <a href="reference.html#command-line-limits">What is missing</a> is listed.</p></details>
<details><summary>Can I keep Docker installed?</summary><p>Yes. On Linux both run next to each other. On a Mac, stop the other one first if both would publish the same ports.</p></details>
<details><summary>Does it need a virtual machine?</summary><p>Not on Linux, or on Windows Pro and Server. A Mac and Windows Home cannot run Linux programs without one, so there Cr8 brings its own.</p></details>
<details><summary>Can Windows Pro run Linux images?</summary><p>Not yet. Windows Pro and Server run Windows images, and Windows Home runs Linux images.</p></details>
<details><summary>Does it work on a Mac with an Intel processor?</summary><p>Not with Cr8's own engine, which has only been tried on Apple processors. The window can control another engine there: <code>cr8 settings engine auto</code>.</p></details>
<details><summary>Why does my system warn about the download?</summary><p>The downloads are not signed yet. The <a href="install.html">install page</a> says what to do.</p></details>
<details><summary>Who can control my containers?</summary><p>Only the user who installed Cr8, and admins. Controlling the engine equals admin rights on that computer.</p></details>
