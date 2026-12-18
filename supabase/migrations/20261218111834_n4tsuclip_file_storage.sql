begin;

alter table public.n4tsuclip_links
    add column storage_relay boolean not null default false;

-- The existing table-level INSERT grant already includes the new column.
grant update (storage_relay) on public.n4tsuclip_links to authenticated;
create policy n4tsuclip_links_update_storage_relay on public.n4tsuclip_links
    for update to authenticated
    using ((select auth.uid()) = owner)
    with check ((select auth.uid()) = owner);

create table public.n4tsuclip_files (
    owner uuid not null,
    device uuid not null,
    recipient uuid not null,
    target uuid not null,
    message uuid not null,
    total smallint not null check (total between 1 and 16),
    manifest text not null check (
        length(manifest) between 4 and 11000
        and length(manifest) % 4 = 0
        and manifest collate "C" ~ '^[A-Za-z0-9+/]+={0,2}$'
    ),
    ready boolean not null default false,
    receipt text check (receipt is null or (ready and receipt collate "C" ~ '^[0-9A-Fa-f]{64}$')),
    created_at timestamptz not null default now(),
    primary key (owner, device, recipient, target, message)
);

-- The primary key also covers the sender lookup.
create index n4tsuclip_files_recipient_idx on public.n4tsuclip_files (recipient, target, created_at)
    where ready;

alter table public.n4tsuclip_files enable row level security;
revoke all on public.n4tsuclip_files from public, anon, authenticated;
grant select, delete on public.n4tsuclip_files to authenticated;
grant insert (owner, device, recipient, target, message, total, manifest)
    on public.n4tsuclip_files to authenticated;
grant update (ready, receipt) on public.n4tsuclip_files to authenticated;

create schema n4tsuclip_private;
revoke all on schema n4tsuclip_private from public, anon;
grant usage on schema n4tsuclip_private to authenticated;

create function n4tsuclip_private.mutually_paired(source_owner uuid, source_device uuid, destination_owner uuid, destination_device uuid)
returns boolean
language sql stable security invoker set search_path = ''
as $$
    select exists (
        select 1 from public.n4tsuclip_links
        where (owner, device, recipient, target) = (source_owner, source_device, destination_owner, destination_device)
    ) and exists (
        select 1 from public.n4tsuclip_links
        where (owner, device, recipient, target) = (destination_owner, destination_device, source_owner, source_device)
    );
$$;

create policy n4tsuclip_files_signed_in on public.n4tsuclip_files
    as restrictive for all to authenticated
    using ((select auth.jwt() ->> 'is_anonymous') is distinct from 'true');

create policy n4tsuclip_files_read on public.n4tsuclip_files
    for select to authenticated
    using ((select auth.uid()) = owner or (ready and (select auth.uid()) = recipient));

create policy n4tsuclip_files_insert on public.n4tsuclip_files
    for insert to authenticated with check (
        (select auth.uid()) = owner
        and n4tsuclip_private.mutually_paired(owner, device, recipient, target)
    );

create policy n4tsuclip_files_update on public.n4tsuclip_files
    for update to authenticated
    using (
        (not ready and (select auth.uid()) = owner)
        or (ready and receipt is null and (select auth.uid()) = recipient)
    )
    with check (
        ready and (
            (receipt is null and (select auth.uid()) = owner)
            or (receipt is not null and (select auth.uid()) = recipient)
        )
    );

-- Installations can share an account. Match the old and new states in the same transition.
create function n4tsuclip_private.check_file_transition()
returns trigger
language plpgsql security invoker set search_path = ''
as $$
begin
    if (not old.ready and new.ready and new.receipt is null and auth.uid() = old.owner)
        or (old.ready and old.receipt is null and new.ready and new.receipt is not null and auth.uid() = old.recipient)
    then
        return new;
    end if;
    raise insufficient_privilege using message = 'Invalid file claim transition';
end;
$$;

create trigger n4tsuclip_files_check_transition
    before update of ready, receipt on public.n4tsuclip_files
    for each row execute function n4tsuclip_private.check_file_transition();

create policy n4tsuclip_files_delete on public.n4tsuclip_files
    for delete to authenticated
    using ((select auth.uid()) = owner or (ready and (select auth.uid()) = recipient));

insert into storage.buckets (id, name, public, file_size_limit, allowed_mime_types)
values ('n4tsuclip-files', 'n4tsuclip-files', false, 4194320, array['application/octet-stream']);

-- Remove payloads through the Storage API before removing their authorization record.
create function n4tsuclip_private.check_file_cleanup()
returns trigger
language plpgsql security definer set search_path = ''
as $$
begin
    if exists (
        select 1 from storage.objects
        where bucket_id = 'n4tsuclip-files'
          and name = any (array(
              select concat_ws('/', old.owner, old.device, old.recipient, old.target, old.message, part)
              from generate_series(0, old.total - 1) as parts(part)
          ))
    ) then
        raise check_violation using message = 'Remove the stored file parts before deleting the transfer';
    end if;
    return old;
end;
$$;

create trigger n4tsuclip_files_check_cleanup
    before delete on public.n4tsuclip_files
    for each row execute function n4tsuclip_private.check_file_cleanup();

-- Parse only canonical names so each part has one key and all casts have bounded input.
create function n4tsuclip_private.file_part_path(object_name text)
returns table (owner uuid, device uuid, recipient uuid, target uuid, message uuid, part smallint)
language sql immutable security invoker set search_path = ''
as $$
    select parts[1]::uuid, parts[2]::uuid, parts[3]::uuid, parts[4]::uuid, parts[5]::uuid, parts[6]::smallint
    from regexp_match(
        object_name collate "C",
        '^' || repeat('([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})/', 5) || '([0-9]|1[0-5])$'
    ) as parsed(parts)
    where parts is not null;
$$;

-- The claim's SELECT policy grants the owner staged access and the recipient ready access.
create function n4tsuclip_private.file_part_visible(object_name text)
returns boolean
language sql stable security invoker set search_path = ''
as $$
    select exists (
        select 1
        from n4tsuclip_private.file_part_path(object_name) p
        join public.n4tsuclip_files f using (owner, device, recipient, target, message)
        where p.part < f.total
    );
$$;

revoke execute on all functions in schema n4tsuclip_private from public, anon;
grant execute on function n4tsuclip_private.mutually_paired(uuid, uuid, uuid, uuid),
    n4tsuclip_private.file_part_path(text), n4tsuclip_private.file_part_visible(text) to authenticated;

create policy n4tsuclip_file_objects_insert on storage.objects
    for insert to authenticated with check (
        bucket_id = 'n4tsuclip-files'
        -- Signed uploads can bypass the pending check when redeemed later.
        and not storage.allow_only_operation('object.sign_upload_url')
        and exists (
            select 1
            from n4tsuclip_private.file_part_path(storage.objects.name) p
            join public.n4tsuclip_files f using (owner, device, recipient, target, message)
            where f.owner = (select auth.uid())
              and not f.ready
              and p.part < f.total
              and n4tsuclip_private.mutually_paired(f.owner, f.device, f.recipient, f.target)
            -- Serialize this authorization check with the claim's ready transition.
            for share of f
        )
    );

create policy n4tsuclip_file_objects_read on storage.objects
    for select to authenticated using (
        bucket_id = 'n4tsuclip-files'
        and not storage.allow_any_operation(array['object.sign', 'object.sign_many'])
        and n4tsuclip_private.file_part_visible(name)
    );

create policy n4tsuclip_file_objects_delete on storage.objects
    for delete to authenticated using (
        bucket_id = 'n4tsuclip-files'
        and n4tsuclip_private.file_part_visible(name)
    );

commit;
