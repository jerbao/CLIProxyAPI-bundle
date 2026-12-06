VERSION := $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
OUT := bin/cliproxy-usage-telemetry-v$(VERSION).so

.PHONY: build clean

build:
	cargo build --release --locked
	mkdir -p bin
	cp target/release/libcliproxy_usage_telemetry.so $(OUT)

clean:
	rm -rf bin target
