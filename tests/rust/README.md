# Rust regression tests

Long-running regressions that need private Rust module access live here. The owning modules include them with `#[cfg(test)]`; they are not part of the server build.

Run these two tests serially with disposable state:

```sh
scratch=$(mktemp -d)
HERMES_HOME="$scratch" ROUTEWISE_VAR_DIR="$scratch" \
  cargo test --locked -- --ignored --test-threads=1
```

`sse_backpressure_capture.rs` writes SSE and JSON captures into the scratch directory. `compaction_retention.rs` uses a fake worker and does not need provider credentials.
