#!/bin/bash
# Runs another check with /tmp on our own file system, on the disk vda. At the
# end the kernel compares its books with what is on the disk.
tell() { echo "$1" > /dev/store || exit 1; }
tell "format vda erase"; tell "open vda"; tell "create vda:tmp"; tell "mount vda:tmp /tmp"; chmod 1777 /tmp
"$@"; code=$?
cd /; tell "check vda"; cat /dev/store; echo "ON DISK: exit status $code"; exit $code
