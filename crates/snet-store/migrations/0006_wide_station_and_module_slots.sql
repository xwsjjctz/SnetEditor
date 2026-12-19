-- Two checks were too narrow for earlier controller firmware versions
-- and for projects whose control station is addressed as station 0:
--
--  * snet_project_catalog / snet_point_catalog required station 1..255. A
--    captured station index of 0 is normal (the sample cabinet reports 0 in the
--    frame header), so importing such a project failed.
--  * the I/O tables required module_index 0..31. The firmware broadcasts two
--    slot ranges, 3..=18 (slots 0..=31) and 60..=75 (slots 32..=63), so every
--    write for the second range was rejected and the console logged
--    "CHECK constraint failed: module_index between 0 and 31".
--
-- SQLite cannot alter a CHECK constraint, so the affected tables are rebuilt.
-- The rebuild happens inside the migration transaction, therefore foreign-key
-- checks are deferred to commit time instead of being switched off. Each new
-- parent table is renamed into place before its child is created, because a
-- child table cannot declare a foreign key to a name that does not exist yet.

PRAGMA defer_foreign_keys = ON;

-- Project catalogue: allow station index 0.
create table snet_project_catalog_new (
    id text primary key,
    project_name text not null,
    station integer not null check (station between 0 and 255),
    station_name text not null,
    fingerprint text not null unique,
    parser_version integer not null check (parser_version > 0),
    data_directory text not null,
    source_label text not null,
    active integer not null default 1 check (active in (0, 1)),
    imported_at text not null default current_timestamp
);
insert into snet_project_catalog_new (
    id, project_name, station, station_name, fingerprint, parser_version,
    data_directory, source_label, active, imported_at
)
select id, project_name, station, station_name, fingerprint, parser_version,
    data_directory, source_label, active, imported_at
from snet_project_catalog;
drop table snet_project_catalog;
alter table snet_project_catalog_new rename to snet_project_catalog;
create unique index uq_snet_project_catalog_active_station
    on snet_project_catalog(station) where active = 1;

create table snet_point_catalog_new (
    project_id text not null references snet_project_catalog(id) on delete cascade,
    station integer not null check (station between 0 and 255),
    packed_index integer not null check (packed_index between 0 and 65535),
    info_id integer not null check (info_id between 0 and 4294967295),
    tag text not null,
    comment text,
    unit_id integer,
    unit text,
    engineering_low real,
    engineering_high real,
    value_type text not null check (value_type in ('float32', 'int32', 'unknown')),
    value_type_code integer not null check (value_type_code between 0 and 3),
    module_address integer check (module_address between 0 and 255),
    channel integer check (channel between 0 and 255),
    base_flags integer not null check (base_flags between 0 and 65535),
    mapping_confidence text not null,
    raw_base blob not null,
    raw_info blob,
    raw_dev blob,
    primary key (project_id, station, packed_index),
    unique (project_id, info_id)
);
insert into snet_point_catalog_new (
    project_id, station, packed_index, info_id, tag, comment, unit_id, unit,
    engineering_low, engineering_high, value_type, value_type_code,
    module_address, channel, base_flags, mapping_confidence, raw_base,
    raw_info, raw_dev
)
select project_id, station, packed_index, info_id, tag, comment, unit_id, unit,
    engineering_low, engineering_high, value_type, value_type_code,
    module_address, channel, base_flags, mapping_confidence, raw_base,
    raw_info, raw_dev
from snet_point_catalog;
drop table snet_point_catalog;
alter table snet_point_catalog_new rename to snet_point_catalog;
create index idx_snet_point_catalog_station_index
    on snet_point_catalog(station, packed_index);
create index idx_snet_point_catalog_tag on snet_point_catalog(tag);

-- Physical I/O: allow module slots 0..63.
create table snet_io_module_latest_new (
    connector_id text not null,
    station integer not null check (station between 0 and 255),
    module_index integer not null check (module_index between 0 and 63),
    module_json text not null,
    sender text not null,
    observed_at text not null,
    observed_millis integer not null,
    stale_after_seconds integer not null check (stale_after_seconds > 0),
    primary key (connector_id, station, module_index)
);
insert into snet_io_module_latest_new (
    connector_id, station, module_index, module_json, sender, observed_at,
    observed_millis, stale_after_seconds
)
select connector_id, station, module_index, module_json, sender, observed_at,
    observed_millis, stale_after_seconds
from snet_io_module_latest;
drop table snet_io_module_latest;
alter table snet_io_module_latest_new rename to snet_io_module_latest;

create table snet_io_channel_latest_new (
    connector_id text not null,
    station integer not null,
    module_index integer not null check (module_index between 0 and 63),
    channel integer not null check (channel between 0 and 31),
    sample_json text not null,
    primary key (connector_id, station, module_index, channel),
    foreign key (connector_id, station, module_index)
        references snet_io_module_latest(connector_id, station, module_index)
        on delete cascade
);
insert into snet_io_channel_latest_new (
    connector_id, station, module_index, channel, sample_json
)
select connector_id, station, module_index, channel, sample_json
from snet_io_channel_latest;
drop table snet_io_channel_latest;
alter table snet_io_channel_latest_new rename to snet_io_channel_latest;
create index idx_snet_io_channel_address
    on snet_io_channel_latest(station, module_index, channel);

create table snet_io_module_history_new (
    connector_id text not null,
    station integer not null,
    module_index integer not null check (module_index between 0 and 63),
    sample_bucket integer not null,
    module_json text not null,
    sender text not null,
    observed_at text not null,
    observed_millis integer not null,
    primary key (connector_id, station, module_index, sample_bucket)
);
insert into snet_io_module_history_new (
    connector_id, station, module_index, sample_bucket, module_json, sender,
    observed_at, observed_millis
)
select connector_id, station, module_index, sample_bucket, module_json, sender,
    observed_at, observed_millis
from snet_io_module_history;
drop table snet_io_module_history;
alter table snet_io_module_history_new rename to snet_io_module_history;
create index idx_snet_io_module_history_time
    on snet_io_module_history (observed_millis);

create table snet_io_channel_history_new (
    connector_id text not null,
    station integer not null check (station between 0 and 255),
    module_index integer not null check (module_index between 0 and 63),
    channel integer not null check (channel between 0 and 31),
    observed_millis integer not null,
    raw_value integer,
    status_raw integer not null,
    diagnostic text not null,
    decoded_value real,
    value real,
    changed integer not null check (changed in (0, 1))
);
insert into snet_io_channel_history_new (
    connector_id, station, module_index, channel, observed_millis, raw_value,
    status_raw, diagnostic, decoded_value, value, changed
)
select connector_id, station, module_index, channel, observed_millis, raw_value,
    status_raw, diagnostic, decoded_value, value, changed
from snet_io_channel_history;
drop table snet_io_channel_history;
alter table snet_io_channel_history_new rename to snet_io_channel_history;

create index idx_snet_io_channel_history_channel_time
    on snet_io_channel_history (connector_id, station, module_index, channel, observed_millis);
create index idx_snet_io_channel_history_time
    on snet_io_channel_history (observed_millis);
