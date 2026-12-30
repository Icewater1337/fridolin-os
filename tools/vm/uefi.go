package main

import (
	"errors"
	"io"
	"os"
	"strings"

	"fridolin-os/parts"
)

// firmware finds what QEMU's machines have in the place of a real computer's.
func firmware(arch string) []string {
	l := []string{"/opt/homebrew/share/qemu/edk2-x86_64-code.fd", "/usr/share/OVMF/OVMF_CODE_4M.fd", "/usr/share/OVMF/OVMF_CODE.fd"}
	if arch == "arm64" {
		l = []string{"/opt/homebrew/share/qemu/edk2-aarch64-code.fd", "/usr/share/AAVMF/AAVMF_CODE.fd"}
	}
	for _, f := range l {
		if _, err := os.Stat(f); err == nil {
			return []string{"-drive", "if=pflash,format=raw,readonly=on,file=" + f}
		}
	}
	fail(errors.New("no firmware found; on Debian it is in the package ovmf"))
	return nil
}

// startsFrom writes the options for the kernel to where a disk keeps those of its
// computer. A stick has no such place.
func startsFrom(disks []string, line string) error {
	if len(disks) == 0 {
		return errors.New("-uefi needs a disk to start from")
	}
	f, err := os.OpenFile(disks[0], os.O_RDWR, 0)
	if err != nil {
		return err
	}
	defer f.Close()
	i, err := f.Stat()
	if err != nil {
		return err
	}
	l, err := parts.ReadTable(f, i.Size())
	if err != nil {
		return err
	}
	for _, p := range l {
		if p.Kind == parts.KindState {
			// What is said twice counts the first time, and the system says this itself.
			line = strings.TrimPrefix(line, "init=/sbin/init")
			for _, w := range strings.Fields(parts.ReadOptions(io.NewSectionReader(f, p.Start, p.Length))) {
				if strings.HasPrefix(w, "keys=") {
					line += " " + w // chosen in the machine
				}
			}
			return parts.WriteOptions(io.NewOffsetWriter(f, p.Start), strings.TrimSpace(line))
		}
	}
	return nil
}
