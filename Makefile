.PHONY: all check

SOURCE:=$(dir $(realpath $(lastword $(MAKEFILE_LIST))))
export RUST_TARGET_PATH=$(SOURCE)/targets

ifeq ($(TARGET),)
	ARCH?=$(shell uname -m)
else
	ARCH?=$(shell echo "$(TARGET)" | cut -d - -f1)
endif

# The built-in Rust target is named armv7a-none-eabi, while the project
# architecture and linker-script name are armv7.
ifeq ($(ARCH),armv7a)
	override ARCH:=armv7
endif

BUILD?=$(CURDIR)/build/$(ARCH)
DESTDIR?=./sysroot

ifeq ($(ARCH),riscv64gc)
	override ARCH:=riscv64
	GNU_TARGET=riscv64-unknown-redox
else ifeq ($(ARCH),i686)
	override ARCH:=i586
	GNU_TARGET=i686-unknown-redox
else ifeq ($(ARCH),armv7)
	GNU_TARGET=arm-none-eabi
else
	GNU_TARGET=$(ARCH)-unknown-redox
endif

OBJCOPY?=$(GNU_TARGET)-objcopy

all: $(BUILD)/kernel $(BUILD)/kernel.sym

LD_SCRIPT=$(SOURCE)/linkers/$(ARCH).ld
LOCKFILE=$(SOURCE)/Cargo.lock
MANIFEST=$(SOURCE)/Cargo.toml
TARGET_SPEC=$(RUST_TARGET_PATH)/$(ARCH)-unknown-kernel.json

# ARMv7-A starts with Rust's built-in target. Other architectures continue
# using the repository's custom JSON target specifications.
ifeq ($(ARCH),armv7)
	RUST_TARGET=armv7a-none-eabi
	TARGET_SPEC_DEP=
	RUST_TARGET_SPEC_ARGS=
else
	RUST_TARGET=$(TARGET_SPEC)
	TARGET_SPEC_DEP=$(TARGET_SPEC)
	RUST_TARGET_SPEC_ARGS=-Z json-target-spec
endif

KERNEL_CARGO_FEATURES?=

$(BUILD):
	mkdir -p "$@"

$(BUILD)/kernel.all: $(LD_SCRIPT) $(LOCKFILE) $(MANIFEST) $(TARGET_SPEC_DEP) $(shell find $(SOURCE) -name "*.rs" -type f) | $(BUILD)
	cargo rustc \
		--bin kernel \
		--manifest-path "$(MANIFEST)" \
		--target "$(RUST_TARGET)" \
		--release \
		-Z build-std=core,alloc -Zbuild-std-features=compiler-builtins-mem \
		$(RUST_TARGET_SPEC_ARGS) \
		--features=$(KERNEL_CARGO_FEATURES) \
		-- \
		-C link-arg=-T -Clink-arg="$(LD_SCRIPT)" \
		-C link-arg=-z -Clink-arg=max-page-size=0x1000 \
		--emit link="$(BUILD)/kernel.all"

$(BUILD)/kernel.sym: $(BUILD)/kernel.all
	$(OBJCOPY) \
		--only-keep-debug \
		"$(BUILD)/kernel.all" \
		"$(BUILD)/kernel.sym"

$(BUILD)/kernel: $(BUILD)/kernel.all
	$(OBJCOPY) \
		--strip-debug \
		"$(BUILD)/kernel.all" \
		"$(BUILD)/kernel"

KERNEL_CHECK_FEATURES?=

check:
	cargo check \
		--bin kernel \
		--manifest-path "$(MANIFEST)" \
		--target "$(RUST_TARGET)" \
		-Z build-std=core,alloc -Zbuild-std-features=compiler-builtins-mem \
		$(RUST_TARGET_SPEC_ARGS) \
		--features=$(KERNEL_CHECK_FEATURES)

clean:
	rm -rf build sysroot target config.toml

install: all
	@mkdir -pv "$(DESTDIR)/usr/lib/boot/"
	cp -v $(BUILD)/kernel.all "$(DESTDIR)/usr/lib/boot/"
	cp -v $(BUILD)/kernel.sym "$(DESTDIR)/usr/lib/boot/"
	cp -v $(BUILD)/kernel "$(DESTDIR)/usr/lib/boot/"

# test if booting
# to ensure it's using this kernel, set COOKBOOK_SOURCE_IDENT env before build
test: all
	$(MAKE) install
	REDOXER_SYSROOT=$(DESTDIR) redoxer exec uname -a

# test with interactive gui
test-gui: all
	$(MAKE) install
	REDOXER_SYSROOT=$(DESTDIR) redoxer exec --gui ion

# test with relibc tests
test-relibc: all
	$(MAKE) install
	REDOXER_SYSROOT=$(DESTDIR) redoxer pkg relibc-tests-bins
	REDOXER_SYSROOT=$(DESTDIR) redoxer exec relibc-tests-runner

ifeq ($(ACID_BENCHMARKS),)
# This tests:
ACID_BENCHMARKS:=
# - base syscall latency
ACID_BENCHMARKS+=invalid_syscall
# - roundtrip CPU cycles for the most basic practical IPC
ACID_BENCHMARKS+=getppid_bench
# - the time it takes to populate page tables, including the allocator
ACID_BENCHMARKS+=pgtbl_populate_bench
# - the lowest achievable latency for switching from context A to context B using IPC
ACID_BENCHMARKS+=ipc_latency_simultaneous
# - performance of fork(3), TLB misses (if perf ctr impld. by CPU), CoW time
ACID_BENCHMARKS+=heavy_forking
endif

ACID_BENCH_REPETITIONS?=10

test-acid: all
	$(MAKE) install
	REDOXER_SYSROOT=$(DESTDIR) redoxer pkg acid-bins
	REDOXER_SYSROOT=$(DESTDIR) redoxer exec --artifact root:/home/root \
		env ACID_BENCH_REPETITIONS=$(ACID_BENCH_REPETITIONS) ACID_BENCH_OUTPUT=/home/root/bench-output.txt \
		acid $(ACID_BENCHMARKS)
