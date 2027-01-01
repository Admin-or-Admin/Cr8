# Contributing

Thank you for helping. Bug reports, ideas and pull requests are all welcome.
For anything larger than a small fix, open an issue first, so we can agree on it before you spend the time.

## Where things are

Each system is a complete project of its own. Open only the folder you need:

| Folder | What it is | A change there checks |
|---|---|---|
| `linux/` | the Linux engine and everything else that is only for Linux | Linux and macOS |
| `windows/` | the Windows engine and everything else that is only for Windows | Windows |
| `macos/` | the macOS side: the small Linux machine (`macos/vm`) that the Linux engine runs in, and its settings | macOS |
| `shared/` | the command line, the service, and what else is the same everywhere | all three |
| `window/` | the Qt window | all three |
| `logo/` | the logo in every format, drawn by `logo/make.py` | nothing |

In each system folder, `src/main.rs` lists the files it uses, `src/platform.rs` talks to the operating system, and
`src/engine/` (Linux and Windows) is the container engine. The files from `shared/` are compiled into each project.
They call `platform`, `engine` and `backend`, and get the ones of the system they are built for.

The Linux and Windows engines are separate on purpose, so that work on one cannot break the other. They started from the
same code, so if you fix a bug in one, please check whether the other has it, or say so in the pull request.

## Build and run

You need Rust and, for the window, CMake, a C++ compiler and Qt 6.8 or newer (on macOS 6.9 or newer).
Build on the system you want to run it on. For Linux:

    cd linux
    cargo build --release                     # the program: linux/target/release/cr8
    cd ..
    cmake -S window -B linux/target/window    # the window, placed next to the program
    cmake --build linux/target/window --config Release
    linux/target/release/cr8

For the others, write `windows` or `macos` in place of `linux`. On Windows, tell the first cmake line where Qt is:
`-DCMAKE_PREFIX_PATH=C:\Qt\6.8.0\msvc2022_64`.

On a Mac there is also the Linux machine. Cr8 builds it itself, with a version that already works, for example the last release:

    CR8=cr8 macos/vm/build.sh     # into macos/target/release/vm

The one for Windows Home is made on Linux with an Intel or AMD processor: `SYSTEM=windows macos/vm/build.sh`, into `windows/target/release/vm`.

Without one, take the `machine` file (`machine-windows` of a release for Windows) from a run of the checks on GitHub, and put `kernel`, `initrd` and `root` into that folder.
Do the same after a change to the Linux engine that you want to try on a Mac.

On Linux and Windows, `cr8 install` sets up the background service, with the version you just built. Run it again after a change.

## Test

| What | How |
|---|---|
| Rust code | `cargo test` and `cargo clippy --tests` in the system's folder |
| The window | `ctest --test-dir linux/target/window -C Release` (sample data, needs no engine) |
| The Linux engine for real | `bash linux/tests/e2e.sh ~/.cache/cr8-test` (no root, does not touch your containers) |
| The Windows engine for real | `windows/tests/e2e.sh NEW_FOLDER` in Git Bash, as admin (installs this version, and removes Cr8 afterwards) |
| The engine on a Mac for real | `macos/tests/e2e.sh NEW_FOLDER` (does not touch your containers) |

Please add a test when you change how something behaves: a unit test next to the code, with fakes in place of the system (`shared/fake.rs`).
Only what needs real containers belongs in `shared/tests/scenarios.sh`, which all three engine tests run. The code uses long lines and is not formatted with `rustfmt`:
keep the style of the code around your change, so that the diff shows only what you changed.

## Pull requests

1. Fork the repository and make a branch from `dev`.
2. Open the pull request to `dev`, which GitHub suggests by itself. One to `main` does not pass the checks. Keep to one topic.
3. The checks run on their own, only for the systems you changed. On your first pull request a maintainer has to start them.
4. A maintainer reviews it and merges it into `dev`. Only the maintainers, @creatorkostas, @JimNikou and @BillisC, can merge.
5. When everything in `dev` works together, a maintainer opens a pull request from `dev` to `main` and merges it with a merge commit.
   Then a new version is built for all systems and published as one release.

So `main` is always the newest release, and `dev` is what comes next. Nobody pushes to either of them directly.

Versions count up by themselves: `v0.1.4`, `v0.1.5` and so on, the same for all systems. If one system does not build, nothing is published.
For a bigger step, change `version` in the `Cargo.toml` files, for example to `0.2.0`.
Changes to `.md` files alone release nothing.

By contributing you agree that your work is under the [Apache License 2.0](LICENSE), like the rest of the project.
Found a security problem? Do not open an issue: see [SECURITY.md](SECURITY.md).
