# dsh-rs: how to test

- While you work, run only the suite you touch, without --release: in app/ `cargo test --offline <name>`, at the root `cargo test --offline -p <crate> --test <file> <name>`. Run everything once, at the end.
- If a repeated `cargo test` compiles again without an edit, the build is broken: fix that first.
- To look for flaky tests, use `tools/stress.sh <crate> <test file> [runs] [test name]`. Never loop over `cargo test`.
- Tests wait for events, never for time. Before releasing a gate or sending the next message, wait for the receipt that proves the previous one was admitted. Read every answer you asked for.
- A test that fails sometimes gets one diagnosis of 10 minutes at most. Then stop and report the panic, the two possible orders and your best guess.
- Old tests may be fixed when the test itself is wrong: show why, and say it in the report.
- Before you look inside GPUI or gpui-kit, read docs/gpui-notes.md.