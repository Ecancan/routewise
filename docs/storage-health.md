# Session and event storage

`GET /health` keeps its normal liveness status. Monitor `storage.disk_state` separately. Routewise probes the filesystem containing `ROUTEWISE_VAR_DIR` (nearest existing ancestor on first start) at startup and every 60 seconds, even while idle. `low` means **at most 1 GiB or at most 5% available to the service**. `unknown` means no sample yet or a failed probe, not healthy. Alert on `low`, sustained `unknown`, or an increase of any `*_errors_total`.

`storage` counters are in memory and reset on restart. `disk_alerts_total` counts transitions into low space. `disk_probe_errors_total`, `session_read_errors_total`, `session_write_errors_total`, `journal_write_errors_total` and `journal_prune_errors_total` count failures. Warnings go to stderr (`routewise.storage`); recurring errors are sampled at powers of two and whenever the error class changes. No identifiers, paths, underlying messages or payloads are included.

The session map and bounded JSONL journal are committed separately via private sibling files, sync and rename. An unsuccessful commit preserves the previous file. A completed worker is not retried: its latest resume point or live event may be missing. A malformed session map is not silently replaced. Disk alarms do not trigger cleanup.

Check `df -h`, `df -i` and read-only usage totals for the service filesystem. Restore capacity or writability with operator approval, confirm `disk_state=ok` and check that error counters stop increasing on subsequent writes. Do not delete session files or replay side-effecting work as a probe.

Regression tests: `cargo test --locked storage -- --nocapture`. Tests inject short writes followed by ENOSPC/EROFS only in the test binary, in a fresh temporary directory. No full volume, privileged mount, live credentials or upstream inference required.
