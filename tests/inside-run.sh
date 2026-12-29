#!/bin/bash
# inside-run.sh [options of machine --] 'command': runs it in a bucket, with the
# same system in there, and passes its result on. "-disk new:MB" is an empty disk.
o=(); while [ $# -gt 1 ]; do
  case $1 in --) ;; new:*) truncate -s "${1#new:}M" /tmp/disk; o+=(/tmp/disk) ;; *) o+=("$1") ;; esac; shift
done
exec /lib/fridolin-os/machine "${o[@]}" -line "init=/sbin/init args=job,$(printf %s "$1" | base64 -w0) ${KERNEL-dump=80}"
