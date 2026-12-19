create table snet_project_catalog (
    id text primary key,
    project_name text not null,
    station integer not null check (station between 1 and 255),
    station_name text not null,
    fingerprint text not null unique,
    parser_version integer not null check (parser_version > 0),
    data_directory text not null,
    source_label text not null,
    active integer not null default 1 check (active in (0, 1)),
    imported_at text not null default current_timestamp
);

create unique index uq_snet_project_catalog_active_station
    on snet_project_catalog(station) where active = 1;

create table snet_point_catalog (
    project_id text not null references snet_project_catalog(id) on delete cascade,
    station integer not null check (station between 1 and 255),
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

create index idx_snet_point_catalog_station_index
    on snet_point_catalog(station, packed_index);
create index idx_snet_point_catalog_tag on snet_point_catalog(tag);
