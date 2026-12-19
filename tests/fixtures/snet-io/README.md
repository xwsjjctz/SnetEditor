# Physical I/O regression tests

The public tests use synthetic signals and an in-memory database. Run them with
`cargo test --locked -p snet-store --test io_capture`.

The optional comparison reads `docs/internal/fixtures/snet-io/vendor-conversions.json`
from the local workspace. Raw scan and controller fixtures stay under
`tests/fixtures/snet-io/`. None of the JSON files are distributed.
A missing local input skips its comparison by default. To require all three inputs
for these two test suites, run the following in a fresh PowerShell session.

```powershell
$env:SNET_REQUIRE_FIXTURES = "1"
try {
    cargo test --locked -p snet-store --test io_capture --test controller_capture
} finally {
    Remove-Item Env:SNET_REQUIRE_FIXTURES
}
```

See the [test implementation](../../../crates/snet-store/tests/io_capture.rs) for
the individual assertions. Keep original measurements separate from expected
results computed by the implementation under test.
