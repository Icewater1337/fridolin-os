#!/bin/bash
# An ordinary Linux as a disk for tests/guest.py: Debian's kernel as it is, busybox, curl
# and tests/guest/init. Runs in a container of Debian; /w is where the disk goes.
set -e
echo "Acquire::Retries 5;" > /etc/apt/apt.conf.d/retries; apt-get update -qq
apt-get install -y -qq --no-install-recommends linux-image-amd64 busybox-static curl ca-certificates systemd-ukify systemd-boot-efi mtools dosfstools cpio kmod xz-utils >/dev/null 2>&1
v=$(ls /lib/modules | head -1); r=/tmp/r; mkdir -p $r/{bin,proc,sys,dev,tmp,etc/ssl/certs,mods}
/bin/busybox --install -s $r/bin; cp --remove-destination /bin/busybox $r/bin/busybox
for f in $r/bin/*; do [ -L $f ] && ln -sf busybox $f; done
cp /usr/bin/curl $r/bin/; cp /etc/ssl/certs/ca-certificates.crt $r/etc/ssl/certs/
for l in $(ldd /usr/bin/curl | grep -o '/[^ ]*') /lib/x86_64-linux-gnu/libnss_dns* /lib/x86_64-linux-gnu/libresolv.so*; do mkdir -p $r$(dirname $l); cp -L $l $r$l; done
i=10; for m in $(modprobe -S $v --show-depends e1000e | awk '/insmod/ {print $2}'); do i=$((i+1)); case $m in *.xz) xz -dc $m > $r/mods/$i.ko;; *) cp $m $r/mods/$i.ko;; esac; done
cp /t/init $r/init; chmod +x $r/init
(cd $r && find . | cpio -o -H newc --quiet | gzip -1 > /tmp/initrd)
ukify build --linux=/boot/vmlinuz-$v --initrd=/tmp/initrd --cmdline="quiet console=tty0 console=ttyS0 panic=-1" --output=/tmp/B.EFI >/dev/null
truncate -s 128M /tmp/disk; mkfs.vfat -F 32 /tmp/disk >/dev/null
mmd -i /tmp/disk ::/EFI ::/EFI/BOOT; mcopy -i /tmp/disk /tmp/B.EFI ::/EFI/BOOT/BOOTX64.EFI
cp --sparse=always /tmp/disk /w/guest.disk; echo "guest: Linux $v"
chmod a+rw /w/guest.disk # on Linux it belongs to root
