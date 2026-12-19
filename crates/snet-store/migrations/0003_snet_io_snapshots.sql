-- Physical Type-1 scans are independent of Type-2 project point identities.
create table snet_io_module_latest (
    connector_id text not null,
    station integer not null check (station between 0 and 255),
    module_index integer not null check (module_index between 0 and 31),
    module_json text not null,
    sender text not null,
    observed_at text not null,
    observed_millis integer not null,
    stale_after_seconds integer not null check (stale_after_seconds > 0),
    primary key (connector_id, station, module_index)
);
create table snet_io_channel_latest (
    connector_id text not null,
    station integer not null,
    module_index integer not null,
    channel integer not null check (channel between 0 and 31),
    sample_json text not null,
    primary key (connector_id, station, module_index, channel),
    foreign key (connector_id, station, module_index)
        references snet_io_module_latest(connector_id, station, module_index)
        on delete cascade
);
create index idx_snet_io_channel_address on snet_io_channel_latest(station, module_index, channel);
create table snet_io_module_history (
    connector_id text not null,
    station integer not null,
    module_index integer not null,
    sample_bucket integer not null,
    module_json text not null,
    sender text not null,
    observed_at text not null,
    observed_millis integer not null,
    primary key (connector_id, station, module_index, sample_bucket)
);
