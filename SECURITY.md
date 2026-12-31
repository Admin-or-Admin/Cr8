# Security

Please do not report security problems in public issues. Use
[Report a vulnerability](https://github.com/Admin-or-Admin/Cr8/security/advisories/new) instead: only the maintainers can read it.
Say which system and version it is about, and how to reproduce it. We fix problems in the newest version of each system.

What to know when judging one:

- Whoever can use Cr8's socket or pipe can control the engine, which equals admin rights on that computer.
  Only the user who installed it, and admins, can connect. A way around that is a security problem.
- A way out of a container that has no extra rights (`--privileged`, `--cap-add`, shared system folders) is one too.
- Windows containers on Windows Pro and Server share the kernel of Windows. Microsoft does not call that a security border, so a way
  out of one through Windows itself is not a problem of Cr8's. One through Cr8 is.
- On Linux, AppArmor and SELinux profiles are not applied. That is a known limit, listed in the README.
