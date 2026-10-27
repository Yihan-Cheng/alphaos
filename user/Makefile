ARCH ?= riscv64
ifeq ($(ARCH),riscv64)
TARGET := riscv64gc-unknown-none-elf
else ifeq ($(ARCH),loongarch64)
TARGET := loongarch64-unknown-none
else
$(error ARCH must be riscv64 or loongarch64)
endif
.PHONY: build
build:
	cargo build --manifest-path ../Cargo.toml --locked --offline --release --target $(TARGET) -p user_lib
