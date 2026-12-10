.PHONY: build test lint dev webui-install webui-build clean

build:
	cargo build --workspace
	cd webui && npm run build

test:
	cargo test --workspace
	cd webui && npm test -- --run

lint:
	cargo clippy --workspace --all-targets -- -D warnings
	cargo fmt --all -- --check

dev:
	cargo run --bin agentic-kanban -- serve

webui-install:
	cd webui && npm install

webui-build:
	cd webui && npm run build

clean:
	cargo clean
	rm -rf webui/dist
