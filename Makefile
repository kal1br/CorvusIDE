.PHONY: test check build run run-go run-php fmt

test:
	cargo test -p ide-core

check:
	cargo check -p ide

build:
	cargo build -p ide

run-go:
	cargo run -p ide -- examples/sample-go examples/sample-go/main.go

run-php:
	cargo run -p ide -- examples/sample-php examples/sample-php/index.php

fmt:
	cargo fmt --all
