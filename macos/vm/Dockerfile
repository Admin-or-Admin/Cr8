# The small Linux machine that Cr8 runs on a Mac, and with SYSTEM=windows on Windows Home: Alpine's kernel, a few of its programs, and cr8.
# macos/vm/build.sh builds it and takes three files out: the kernel, `root` with the system itself, and an initrd that is
# just enough to use that. The system is a compressed disk image and not part of the initrd, because an initrd is
# unpacked into memory and stays there.
FROM rust:alpine AS cr8
RUN apk add --no-cache musl-dev
WORKDIR /src/linux
COPY linux/Cargo.toml linux/Cargo.lock ./
COPY linux/src src
COPY shared ../shared
ARG QUICK=
# Not static, because it loads libcurl while it runs.
RUN if [ -n "$QUICK" ]; then export CARGO_PROFILE_RELEASE_LTO=off CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 CARGO_PROFILE_RELEASE_OPT_LEVEL=0; fi; \
 RUSTFLAGS="-C target-feature=-crt-static" cargo build --release --locked && cp target/release/cr8 /cr8

FROM alpine:3.25 AS machine
ARG SYSTEM=macos
RUN apk add --no-cache cpio zstd linux-virt kmod squashfs-tools
RUN mkdir -p /root-fs/etc/apk && cp -r /etc/apk/keys /etc/apk/repositories /root-fs/etc/apk/ \
 && apk add --no-cache --root /root-fs --initdb alpine-baselayout busybox busybox-binsh kmod iproute2-minimal iptables curl ca-certificates-bundle procps-ng btrfs-progs e2fsprogs e2fsprogs-extra losetup util-linux-misc libgcc
COPY --from=cr8 /cr8 /root-fs/usr/bin/cr8
COPY macos/vm/root /root-fs
COPY ${SYSTEM}/vm/modules /modules
COPY macos/vm/init /start/init
# Only the modules on the list, with everything they need.
RUN set -e; v=$(ls /lib/modules); to=/root-fs/lib/modules/$v; mkdir -p $to; \
 for m in $(grep -v '^#' /modules); do modprobe -S $v -D $m >/tmp/m 2>/dev/null || { echo "no module $m"; exit 1; }; awk '$1 == "insmod" { print $2 }' /tmp/m; done | sort -u | while read f; do mkdir -p $to/$(dirname ${f#/lib/modules/$v/}); cp $f $to/${f#/lib/modules/$v/}; done; \
 cp /lib/modules/$v/modules.order /lib/modules/$v/modules.builtin /lib/modules/$v/modules.builtin.modinfo $to/; depmod -b /root-fs $v; \
 grep -v '^#' /modules > /root-fs/etc/modules-at-start; \
 rm -rf /root-fs/var/cache /root-fs/usr/share/man /root-fs/lib/apk /root-fs/boot; mkdir -p /root-fs/data /root-fs/temp /root-fs/mac /root-fs/rosetta; \
 chmod +x /root-fs/sbin/cr8-*; mkdir /out; du -sh /root-fs; \
 mksquashfs /root-fs /out/root -comp zstd -Xcompression-level 19 -b 256K -noappend -quiet -no-progress; \
 mkdir -p /small/bin /small/lib /small/dev /small/sys /small/new; cp /root-fs/bin/busybox /small/bin/; cp /root-fs/lib/ld-musl-*.so.1 /small/lib/; ln -s busybox /small/bin/sh; cp /start/init /small/init; chmod +x /small/init; \
 for m in $([ $SYSTEM = windows ] && echo hv_storvsc sd_mod || echo virtio_blk) squashfs overlay; do modprobe -S $v -D $m | awk '$1 == "insmod" { print $2 }'; done | awk '!seen[$0]++' | while read f; do n=$(basename ${f%.gz}); case $f in *.gz) gunzip -c $f;; *) cat $f;; esac > /small/lib/$n; echo /lib/$n >> /small/modules; done; \
 (cd /small && find . | cpio -o -H newc --quiet | zstd -19 -q -o /out/initrd); \
 k=/boot/vmlinuz-virt; if [ "$(dd if=$k bs=1 skip=4 count=4 2>/dev/null)" = zimg ]; then \
   n() { od -An -tu4 -j$1 -N4 $k | tr -d ' '; }; tail -c +$(($(n 8)+1)) $k | head -c $(n 12) > /tmp/k; \
   case $(dd if=$k bs=1 skip=24 count=4 2>/dev/null) in gzip) gunzip -c </tmp/k >/out/kernel;; zstd*) zstd -dc </tmp/k >/out/kernel;; *) echo "unknown kernel packing"; exit 1;; esac; \
 else gunzip -c $k > /out/kernel 2>/dev/null || cp $k /out/kernel; fi; \
 if [ $SYSTEM = windows ]; then apk add --no-cache qemu-img && qemu-img convert -f raw -O vpc -o subformat=fixed,force_size=on /out/root /out/root.vhd && rm /out/root; fi; \
 (cat /root-fs/lib/apk/db/installed 2>/dev/null || true; echo "linux-virt $v") > /dev/null; ls -la /out
CMD ["true"]
