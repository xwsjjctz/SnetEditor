create table snet_point_latest (
    connector_id text not null,
    station integer not null check (station between 0 and 255),
    packed_index integer not null check (packed_index between 0 and 65535),
    raw_value integer check (raw_value between 0 and 4294967295),
    alarm_raw integer check (alarm_raw between 0 and 65535),
    quality_raw integer check (quality_raw between 0 and 65535),
    value_updated_at text,
    value_updated_epoch integer,
    alarm_updated_at text,
    alarm_updated_epoch integer,
    quality_updated_at text,
    quality_updated_epoch integer,
    last_sender text not null,
    last_received_at text not null,
    last_received_epoch integer not null,
    stale_after_seconds integer not null check (stale_after_seconds > 0),
    primary key (connector_id, station, packed_index)
);

create index idx_snet_point_latest_station_index
    on snet_point_latest (station, packed_index);
create index idx_snet_point_latest_received
    on snet_point_latest (last_received_epoch desc);

create table snet_point_history (
    connector_id text not null,
    station integer not null check (station between 0 and 255),
    packed_index integer not null check (packed_index between 0 and 65535),
    sample_bucket integer not null,
    observed_at text not null,
    observed_epoch integer not null,
    raw_value integer not null check (raw_value between 0 and 4294967295),
    alarm_raw integer check (alarm_raw between 0 and 65535),
    quality_raw integer check (quality_raw between 0 and 65535),
    sender text not null,
    primary key (connector_id, station, packed_index, sample_bucket)
);

create index idx_snet_point_history_point_time
    on snet_point_history (station, packed_index, observed_epoch desc);
