# Optional live regression inputs

Captured datagrams and reference outputs stay local. The public repository
contains tests and selected derived expectations. The recording manifest is
not required to build or run synthetic tests.

For a local comparison, see [field_capture.rs](../../../crates/snet-protocol/tests/field_capture.rs).
Missing captures skip their checks unless `SNET_REQUIRE_FIXTURES=1` is set.
For self-contained checks see [receive compatibility](../../../docs/receive-compatibility.md).
