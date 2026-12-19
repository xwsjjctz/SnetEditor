-- Type-1 subtype 1 controller status, one row per station and controller.
-- The controller is keyed by the SNet address it reports (payload +0x20).
create table snet_controller_latest (
    connector_id text not null,
    station integer not null check (station between 0 and 255),
    snet_address integer not null check (snet_address between 0 and 255),
    status_json text not null,
    sender text not null,
    observed_at text not null,
    observed_millis integer not null,
    stale_after_seconds integer not null check (stale_after_seconds > 0),
    primary key (connector_id, station, snet_address)
);
-- Type-1 subtype 23 module communication counters. The baseline is an
-- earlier observation kept by the receiver so readers can show deltas.
create table snet_io_comm_latest (
    connector_id text not null,
    station integer not null check (station between 0 and 255),
    counters_json text not null,
    baseline_json text,
    baseline_millis integer,
    sender text not null,
    observed_at text not null,
    observed_millis integer not null,
    stale_after_seconds integer not null check (stale_after_seconds > 0),
    primary key (connector_id, station),
    check ((baseline_json is null) = (baseline_millis is null))
);
