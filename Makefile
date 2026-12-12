.PHONY: test check build run run-go run-php fmt

test:
	cargo test -p corvus-core

check:
	cargo check -p corvus-ide

build:
	cargo build -p corvus-ide

run-go:
	cargo run -p corvus-ide -- examples/sample-go examples/sample-go/main.go

run-php:
	cargo run -p corvus-ide -- examples/sample-php examples/sample-php/index.php

fmt:
	cargo fmt --all
