-- Rolling per-channel I/O history for the debugging UI. Rows are written on
-- raw/status change plus a periodic keep-alive, and purged after one hour.
create table snet_io_channel_history (
    connector_id text not null,
    station integer not null check (station between 0 and 255),
    module_index integer not null check (module_index between 0 and 31),
    channel integer not null check (channel between 0 and 31),
    observed_millis integer not null,
    raw_value integer,
    status_raw integer not null,
    diagnostic text not null,
    decoded_value real,
    value real,
    changed integer not null check (changed in (0, 1))
);
create index idx_snet_io_channel_history_channel_time
    on snet_io_channel_history (connector_id, station, module_index, channel, observed_millis);
create index idx_snet_io_channel_history_time
    on snet_io_channel_history (observed_millis);
create index idx_snet_io_module_history_time
    on snet_io_module_history (observed_millis);
