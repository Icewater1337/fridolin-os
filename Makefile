# make run      build everything and start the system on this terminal, with a disk
# make check    build everything and run all checks in virtual machines
# make fridolin start the system with fridolin in it, for http://127.0.0.1:18765,
#               FrIDE, for http://127.0.0.1:17777, and PCs, for http://127.0.0.1:17779
# make check RUNS=100   the same, with 100 runs of Claude Code in a row
# make node     a machine that joins your running fridolin, see docs/NODE.md
# make fridolin-inside  fridolin's own tests and its brains in cells, inside it
# make fride-check      FrIDE with buckets, inside it (x86-64)
# make fridolin-node    a core and a node, two machines, all by themselves
# make fridolin-published   the newest published fridolin comes to a core and its node (internet)
# make fridolin-move    the core moves: from Docker to this system, between two with it, and back
# ARCH=arm64 builds for ARM instead of x86-64 (needs no emulation on a Mac).
ARCH ?= amd64
RUNS ?= 3
ONLY ?=
JOBS ?= 0
export PATH := $(PATH):/opt/homebrew/opt/rustup/bin:/opt/homebrew/opt/go/bin

TARGET_amd64 = x86_64-unknown-none
TARGET_arm64 = aarch64-unknown-none-softfloat
TARGET = $(TARGET_$(ARCH))
IMAGE = out/root-$(ARCH).img
TOOLS = out/mkimage out/vm out/check

all: out/kernel-$(ARCH) $(IMAGE) $(TOOLS)

run: all
	@out/vm -arch $(ARCH) -net user -disk out/data-$(ARCH).disk

check: all out/small-$(ARCH).img out/loader-$(ARCH).efi
	@out/check -arch $(ARCH) -runs $(RUNS) -j $(JOBS) $(ONLY)

# cargo knows itself what is out of date.
out/kernel-amd64: FORCE | out
	@cd kernel && cargo build --quiet --release --target $(TARGET)
	@cmp -s kernel/target/$(TARGET)/release/kernel $@ || cp kernel/target/$(TARGET)/release/kernel $@

out/kernel-arm64: FORCE out/mkimage | out
	@cd kernel && cargo build --quiet --release --target $(TARGET)
	@out/mkimage -flat kernel/target/$(TARGET)/release/kernel -o $@

# The same kernel once more, for the machines in the machine: what is inside of
# a bucket (docs/BUCKETS.md).
out/lean-$(ARCH): out/kernel-$(ARCH) out/mkimage
	@out/mkimage -lean out/kernel-$(ARCH) -o $@
INSIDE_amd64 = out/lean-amd64=/lib/fridolin-os/kernel
INSIDE = $(INSIDE_$(ARCH)) out/loader-$(ARCH).efi=/lib/fridolin-os/loader.efi
INNER = $(foreach f,$(INSIDE),$(firstword $(subst =, ,$(f))))
# What PCs in machines of ours start with, Windows for example (docs/WINDOWS.md).
FIRMWARE_amd64 = out/firmware=/usr/lib/fridolin-os
FIRMWARE = $(FIRMWARE_$(ARCH))
FIRMWARE_FILES = $(if $(FIRMWARE),out/firmware/pc-firmware)
out/firmware/pc-firmware: image/Dockerfile | out
	docker build --platform linux/amd64 --target firmware --output type=local,dest=out/firmware image && touch $@

# The loader, for the firmware of a real computer or a virtual one.
out/loader-$(ARCH).efi: FORCE out/mkimage | out
	@cd loader && cargo build --quiet --release --target $(TARGET)
	@out/mkimage -efi loader/target/$(TARGET)/release/loader -o $@

# Kernel and image in one file: what a slot of a disk has, and what an update is.
VERSION := $(shell git describe --tags --always --dirty 2>/dev/null)
MADE := $(shell git log -1 --format=%ct 2>/dev/null || date +%s)
OPTIONS = init=/sbin/init
out/%-$(ARCH).fos: out/%-$(ARCH).img out/kernel-$(ARCH) out/mkimage
	@out/mkimage -system out/kernel-$(ARCH) -version "$(VERSION)" -made $(MADE) -options "$(OPTIONS)" -o $@ $<
# An update of a running system, signed with a key of whoever builds it. Its public
# half has to be in the system: see docs/INSTALL.md.
UPDATE_KEY ?= $(HOME)/.config/fridolin-os/update-key
KNOWN = $(addsuffix =/etc/system/update-keys,$(wildcard $(UPDATE_KEY).pub))
out/%-$(ARCH).update: out/%-$(ARCH).fos
	@[ -e $(UPDATE_KEY) ] || { echo 'there is no key to sign with: make key, once'; exit 1; }
	@out/mkimage -update $(UPDATE_KEY) -o $@ $<
# Never over an old one.
key: out/mkimage
	@mkdir -p $(dir $(UPDATE_KEY))
	@out/mkimage -newkey -o $(UPDATE_KEY) > $(UPDATE_KEY).pub.new && mv $(UPDATE_KEY).pub.new $(UPDATE_KEY).pub && echo 'the key is in $(UPDATE_KEY): keep a copy of it, and give it to nobody'

# A system with little in it, for the checks that install and update.
SPARE = usr/local/bin/node,usr/local/bin/claude,usr/local/lib,usr/local/include,usr/local/share,usr/share,usr/lib/python3.11,usr/lib/git-core,usr/lib/node_modules,usr/local/bin/gh,usr/bin/rg,usr/bin/perl,usr/bin/git,usr/bin/python3.11,var/lib,opt
out/small-$(ARCH).img: tests/picture.sh out/root-$(ARCH).tar out/init-$(ARCH) out/mkimage $(INNER) $(shell find image/files -type f)
	@out/mkimage -o $@ -drop $(DROP),$(SPARE) out/root-$(ARCH).tar image/files=/ out/init-$(ARCH)=/sbin/init $(INSIDE) tests/picture.sh=/tests/picture.sh
# And what goes onto a stick.
out/%-$(ARCH).stick: out/%-$(ARCH).fos out/loader-$(ARCH).efi
	@out/mkimage -stick out/loader-$(ARCH).efi -o $@ $<

# A disk on which the system is installed already, for tests.
out/%-$(ARCH).disk0: out/%-$(ARCH).fos out/loader-$(ARCH).efi
	@out/mkimage -disk out/loader-$(ARCH).efi -size $(DISK) -o $@ $<
DISK = 8

out/vm: $(wildcard tools/vm/*.go parts/*.go)
out/mkimage: $(wildcard tools/mkimage/*.go parts/*.go)
out/mkimage out/vm out/check: out/%: tools/%/main.go go.mod | out
	go build -o $@ ./tools/$*

out/init-$(ARCH): $(wildcard init/*.go init/*.html parts/*.go pc/*.go) go.mod | out
	CGO_ENABLED=0 GOOS=linux GOARCH=$(ARCH) go build -trimpath -ldflags=-s -o $@ ./init

# The program for containers, in Blood (docs/CONTAINERS.md).
out/containers-$(ARCH)/containers: $(wildcard containers/*) | out
	docker build --quiet --platform linux/$(ARCH) --target program --output type=local,dest=$(@D) containers > /dev/null && touch $@
CONTAINERS = out/containers-$(ARCH)/containers

# Docker only fetches and unpacks the ordinary programs.
out/root-$(ARCH).tar: image/Dockerfile | out
	docker build --platform linux/$(ARCH) --target tests --output type=tar,dest=$@ image

DROP = .dockerenv,etc/mtab,usr/include,usr/share/i18n,opt/yarn-v1.22.22
WHOLE = -drop $(DROP) out/system-$(ARCH).tar image/files=/ image/system=/ out/init-$(ARCH)=/sbin/init $(INSIDE) $(FIRMWARE) $(KNOWN) out/fridolin-$(ARCH)=/opt/fridolin/fridolin $(FRIDOLIN)/tools=/opt/fridolin/tools out/fride-$(ARCH)=/opt/fride/fride $(CONTAINERS)=/usr/bin/containers
comma := ,
$(IMAGE): out/root-$(ARCH).tar out/init-$(ARCH) $(CONTAINERS) out/mkimage $(INNER) $(FIRMWARE_FILES) $(shell find tests image/files image/system -type f -not -name '*.pyc')
	out/mkimage -o $@ -drop $(DROP) out/root-$(ARCH).tar image/files=/ out/init-$(ARCH)=/sbin/init $(CONTAINERS)=/usr/bin/containers $(INSIDE) $(FIRMWARE) tests=/tests image/system/etc/system/services/containers=/tests/containers.service \
	  tests/package=/opt/fridolin image/system/usr/lib/fridolin-os/fridolin=/usr/lib/fridolin-os/fridolin image/system/usr/local/sbin=/usr/local/sbin image/system/etc/system/services/fridolin-update=/etc/system/services/fridolin-update

# The system with fridolin, built from the checkout next to this one. That
# one is only read. FRIDOLIN names another place.
FRIDOLIN ?= ../fridolin
SYSTEM = out/system-$(ARCH).img
out/system-$(ARCH).tar: image/Dockerfile | out
	docker build --platform linux/$(ARCH) --target system --output type=tar,dest=$@ image

out/fridolin-$(ARCH): FORCE | out
	cd $(FRIDOLIN) && CGO_ENABLED=0 GOOS=linux GOARCH=$(ARCH) go build -trimpath -buildvcs=false -ldflags "-s -w -X $$(go list -m)/internal/version.version=$$(git describe --tags --always --abbrev=8)" -o $(CURDIR)/$@ ./cmd/fridolin

# FrIDE, built from what a checkout knows of its repository's main branch. FRIDE
# names another place, also in local.mk, a file for this computer only.
-include local.mk
FRIDE ?= ../fride
FRIDE_AT ?= origin/main
FRIDE_SOURCE = out/fride-src
$(FRIDE_SOURCE)/version: FORCE | out
	@python3 tools/copy-of.py $(FRIDE) $(FRIDE_AT) $(FRIDE_SOURCE)

out/fride-$(ARCH): $(FRIDE_SOURCE)/version
	cd $(FRIDE_SOURCE) && CGO_ENABLED=0 GOOS=linux GOARCH=$(ARCH) go build -trimpath -buildvcs=false -ldflags "-s -w -X main.version=$$(cat version)" -o $(CURDIR)/$@ .

$(SYSTEM): out/system-$(ARCH).tar out/init-$(ARCH) $(CONTAINERS) out/fridolin-$(ARCH) out/fride-$(ARCH) out/mkimage $(INNER) $(FIRMWARE_FILES) $(shell find image/files image/system -type f)
	out/mkimage -o $@ $(WHOLE)

system: out/kernel-$(ARCH) $(SYSTEM) out/vm

MACHINES_amd64 = -machines# for FrIDE's buckets
fridolin: system
	@out/vm -arch $(ARCH) -mem 6G $(MACHINES_$(ARCH)) -image $(SYSTEM) -net user,hostfwd=tcp:127.0.0.1:18765-:18765,hostfwd=tcp:127.0.0.1:17777-:17778,hostfwd=tcp:127.0.0.1:17779-:17781 -append "window=17778:17777 window=17781:17779" -disk out/fridolin-$(ARCH).disk

# A node of a core that runs elsewhere: see docs/NODE.md. The disk is a file that
# takes only as much as is in it.
node: system
	@[ -e out/node-$(ARCH).disk ] || python3 -c 'open("out/node-$(ARCH).disk", "wb").truncate(16 << 30)'
	@out/vm -arch $(ARCH) -mem 4G -image $(SYSTEM) -net user -disk out/node-$(ARCH).disk

fridolin-check: system
	python3 tests/fridolin.py $(ARCH)

# fridolin's own tests, and its brains in cells. The source is a copy of what
# the checkout has committed. "archtest" looks at the source only.
SOURCE = out/fridolin-src
TESTS = out/fridolin-tests-$(ARCH)
PACKAGES = ./internal/... ./container/... ./cmd/...
$(SOURCE)/version: FORCE | out
	@v=$$(git -C $(FRIDOLIN) rev-parse HEAD); [ "$$(cat $@ 2>/dev/null)" = "$$v" ] || { mkdir -p $(SOURCE) && git -C $(FRIDOLIN) archive HEAD | tar -x -C $(SOURCE) && echo $$v > $@; }

$(TESTS)/list: $(SOURCE)/version
	mkdir -p $(TESTS)
	cd $(SOURCE) && CGO_ENABLED=0 GOOS=linux GOARCH=$(ARCH) go test -p 4 -c -vet=off -ldflags "-s -w" -o $(CURDIR)/$(TESTS)/ $(PACKAGES) > /dev/null
	cd $(SOURCE) && go list -f '{{if or .TestGoFiles .XTestGoFiles}}{{.ImportPath}}{{end}}' $(PACKAGES) | sed 's#.*/fridolin/##' | grep . | grep -v archtest > $(CURDIR)/$(TESTS)/list

# Two parts that do not need each other.
fridolin-node: system out/tailnet-for-tests
	python3 tests/node.py $(ARCH) coding & p=$$!; r=0; python3 tests/node.py $(ARCH) $(MINUTES) || r=1; wait $$p || r=1; exit $$r

fridolin-published: system out/tailnet-for-tests
	python3 tests/published.py $(ARCH) $(VERSION_OF_FRIDOLIN)

# Two parts that do not need each other. The second waits 18 minutes for a move that was
# broken off; OWN= leaves it out.
OWN ?= yes
fridolin-move: system out/tailnet-for-tests
	python3 tests/move.py $(ARCH) & p=$$!; r=0; $(if $(OWN),python3 tests/move.py $(ARCH) own || r=1;) wait $$p || r=1; exit $$r

# Tailscale's own test server, built with the versions that fridolin uses.
out/tailnet-for-tests: tests/tailnet/main.go $(SOURCE)/version
	mkdir -p $(SOURCE)/cmd/tailnet-for-tests && cp tests/tailnet/main.go $(SOURCE)/cmd/tailnet-for-tests/
	cd $(SOURCE) && GOFLAGS=-mod=mod go build -o ../tailnet-for-tests ./cmd/tailnet-for-tests

# Two images: one with everything would be too large for QEMU's x86-64 machine.
fridolin-inside: system $(TESTS)/list
	out/mkimage -o out/brains-$(ARCH).img $(WHOLE) tests=/tests
	out/mkimage -o out/inside-$(ARCH).img $(subst $(DROP),$(DROP)$(comma)usr/local/bin/claude,$(WHOLE)) $(SOURCE)=/src $(TESTS)=/src/tests-bin tests=/tests
	python3 tests/inside.py $(ARCH) $(ONLY)

# FrIDE with buckets: its own tests with real sandboxes, unchanged, and two buckets
# at work of which one crashes. ONLY names one of them, see tests/fride.py.
fride-check: system
	mkdir -p out/fride-tests-$(ARCH)
	cd $(FRIDE_SOURCE) && CGO_ENABLED=0 GOOS=linux GOARCH=$(ARCH) go test -c -vet=off -ldflags "-s -w" -o $(CURDIR)/out/fride-tests-$(ARCH)/whole .
	cd $(FRIDE_SOURCE) && CGO_ENABLED=0 GOOS=linux GOARCH=$(ARCH) go test -c -vet=off -ldflags "-s -w" -o $(CURDIR)/out/fride-tests-$(ARCH)/bucket ./internal/bucket
	out/mkimage -o out/fride-check-$(ARCH).img $(WHOLE) out/fride-tests-$(ARCH)=/usr/src/fride-tests tests=/tests
	python3 tests/fride.py $(ARCH) $(ONLY)

# A PC of ours with an ordinary Linux in it (docs/WINDOWS.md). x86-64 only.
guest-check: all out/guest/guest.disk
	python3 tests/guest.py
out/guest/guest.disk: tests/guest/make.sh tests/guest/init
	mkdir -p out/guest
	docker run --rm --platform linux/amd64 -v "$(CURDIR)/out/guest:/w" -v "$(CURDIR)/tests/guest:/t:ro" debian:trixie bash /t/make.sh

out:
	mkdir -p out

lint:
	cd kernel && cargo clippy --quiet --release --target $(TARGET) -- -D warnings
	cd loader && cargo clippy --quiet --release --target $(TARGET) -- -D warnings
	go vet ./tools/... ./parts ./pc
	go test ./pc
	GOOS=linux GOARCH=$(ARCH) go vet ./init/...

# Large, and used again.
.SECONDARY:
FORCE:
.PHONY: all key system guest-check fride-check fridolin fridolin-check fridolin-inside fridolin-node fridolin-move fridolin-published node run check lint FORCE
