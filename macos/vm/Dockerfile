# The small Linux machine that BetterDocker runs on a Mac: Alpine's kernel, a few of its programs, and bd.
# macos/vm/build.sh builds it and takes the two files out.
FROM rust:alpine AS bd
RUN apk add --no-cache musl-dev
WORKDIR /src/linux
COPY linux/Cargo.toml linux/Cargo.lock ./
COPY linux/src src
COPY shared ../shared
# Not static, because it loads libcurl while it runs.
RUN RUSTFLAGS="-C target-feature=-crt-static" cargo build --release --locked && cp target/release/bd /bd

FROM alpine:3.25 AS machine
RUN apk add --no-cache cpio zstd linux-virt kmod
RUN mkdir -p /root-fs/etc/apk && cp -r /etc/apk/keys /etc/apk/repositories /root-fs/etc/apk/ \
 && apk add --no-cache --root /root-fs --initdb alpine-baselayout busybox busybox-binsh kmod iproute2-minimal iptables curl ca-certificates-bundle procps-ng btrfs-progs e2fsprogs e2fsprogs-extra losetup util-linux-misc libgcc
COPY --from=bd /bd /root-fs/usr/bin/bd
COPY macos/vm/root /root-fs
COPY macos/vm/modules /modules
# Only the modules on the list, with everything they need.
RUN set -e; v=$(ls /lib/modules); to=/root-fs/lib/modules/$v; mkdir -p $to; \
 for m in $(grep -v '^#' /modules); do modprobe -S $v -D $m >/tmp/m 2>/dev/null || { echo "no module $m"; exit 1; }; awk '$1 == "insmod" { print $2 }' /tmp/m; done | sort -u | while read f; do mkdir -p $to/$(dirname ${f#/lib/modules/$v/}); cp $f $to/${f#/lib/modules/$v/}; done; \
 cp /lib/modules/$v/modules.order /lib/modules/$v/modules.builtin /lib/modules/$v/modules.builtin.modinfo $to/; depmod -b /root-fs $v; \
 grep -v '^#' /modules > /root-fs/etc/modules-at-start; \
 rm -rf /root-fs/var/cache /root-fs/usr/share/man /root-fs/lib/apk /root-fs/boot; mkdir -p /root-fs/data /root-fs/temp /root-fs/mac /root-fs/rosetta; \
 chmod +x /root-fs/init /root-fs/sbin/bd-*; mkdir /out; du -sh /root-fs; \
 (cd /root-fs && find . | cpio -o -H newc --quiet | zstd -19 -T0 -q -o /out/initrd); \
 k=/boot/vmlinuz-virt; if [ "$(dd if=$k bs=1 skip=4 count=4 2>/dev/null)" = zimg ]; then \
   n() { od -An -tu4 -j$1 -N4 $k | tr -d ' '; }; tail -c +$(($(n 8)+1)) $k | head -c $(n 12) > /tmp/k; \
   case $(dd if=$k bs=1 skip=24 count=4 2>/dev/null) in gzip) gunzip -c </tmp/k >/out/kernel;; zstd*) zstd -dc </tmp/k >/out/kernel;; *) echo "unknown kernel packing"; exit 1;; esac; \
 else gunzip -c $k > /out/kernel 2>/dev/null || cp $k /out/kernel; fi; \
 (cat /root-fs/lib/apk/db/installed 2>/dev/null || true; echo "linux-virt $v") > /dev/null; ls -la /out
CMD ["true"]
