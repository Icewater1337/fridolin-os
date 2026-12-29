# make run      build everything and start the system on this terminal, with a disk
# make check    build everything and run all checks in virtual machines
# make fridolin start the system with fridolin in it, for http://127.0.0.1:18765
# make check RUNS=100   the same, with 100 runs of Claude Code in a row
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

check: all
	@out/check -arch $(ARCH) -runs $(RUNS) -j $(JOBS) $(ONLY)

# cargo knows itself what is out of date.
out/kernel-amd64: FORCE | out
	@cd kernel && cargo build --quiet --release --target $(TARGET)
	@cmp -s kernel/target/$(TARGET)/release/kernel $@ || cp kernel/target/$(TARGET)/release/kernel $@

out/kernel-arm64: FORCE out/mkimage | out
	@cd kernel && cargo build --quiet --release --target $(TARGET)
	@out/mkimage -flat kernel/target/$(TARGET)/release/kernel -o $@

out/vm: tools/vm/cut.go tools/vm/cable.go
out/mkimage out/vm out/check: out/%: tools/%/main.go go.mod | out
	go build -o $@ ./tools/$*

out/init-$(ARCH): $(wildcard init/*.go) go.mod | out
	CGO_ENABLED=0 GOOS=linux GOARCH=$(ARCH) go build -trimpath -ldflags=-s -o $@ ./init

# Docker only fetches and unpacks the ordinary programs.
out/root-$(ARCH).tar: image/Dockerfile | out
	docker build --platform linux/$(ARCH) --target tests --output type=tar,dest=$@ image

DROP = .dockerenv,etc/mtab,usr/include,usr/share/i18n,opt/yarn-v1.22.22
$(IMAGE): out/root-$(ARCH).tar out/init-$(ARCH) out/mkimage $(shell find tests image/files -type f -not -name '*.pyc')
	out/mkimage -o $@ -drop $(DROP) out/root-$(ARCH).tar image/files=/ out/init-$(ARCH)=/sbin/init tests=/tests

# The system with fridolin, built from the checkout next to this one. That
# one is only read. FRIDOLIN names another place.
FRIDOLIN ?= ../fridolin
SYSTEM = out/system-$(ARCH).img
out/system-$(ARCH).tar: image/Dockerfile | out
	docker build --platform linux/$(ARCH) --target system --output type=tar,dest=$@ image

out/fridolin-$(ARCH): FORCE | out
	cd $(FRIDOLIN) && CGO_ENABLED=0 GOOS=linux GOARCH=$(ARCH) go build -trimpath -buildvcs=false -ldflags "-s -w -X $$(go list -m)/internal/version.version=$$(git describe --tags --always)" -o $(CURDIR)/$@ ./cmd/fridolin

$(SYSTEM): out/system-$(ARCH).tar out/init-$(ARCH) out/fridolin-$(ARCH) out/mkimage $(shell find image/files image/system -type f)
	out/mkimage -o $@ -drop $(DROP) out/system-$(ARCH).tar image/files=/ image/system=/ out/init-$(ARCH)=/sbin/init out/fridolin-$(ARCH)=/opt/fridolin/fridolin $(FRIDOLIN)/tools=/opt/fridolin/tools

system: out/kernel-$(ARCH) $(SYSTEM) out/vm

fridolin: system
	@out/vm -arch $(ARCH) -mem 6G -image $(SYSTEM) -net user,hostfwd=tcp:127.0.0.1:18765-:18765 -disk out/fridolin-$(ARCH).disk

fridolin-check: system
	python3 tests/fridolin.py $(ARCH)

out:
	mkdir -p out

lint:
	cd kernel && cargo clippy --quiet --release --target $(TARGET) -- -D warnings
	go vet ./tools/...
	GOOS=linux GOARCH=$(ARCH) go vet ./init/...

FORCE:
.PHONY: all system fridolin fridolin-check run check lint FORCE
