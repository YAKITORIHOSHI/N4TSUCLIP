-- Run with psql -v ON_ERROR_STOP=1 against a disposable Supabase database with both migrations applied.
begin;

-- These tests exercise metadata only. Match the Storage API's DELETE setting for the fixture rows.
set local storage.allow_delete_query = 'true';

create function pg_temp.expect_sql(statement text, expected text)
returns void language plpgsql as $$
declare
    affected bigint;
    actual text;
begin
    begin
        execute statement;
        get diagnostics affected = row_count;
        actual := affected::text;
    exception when others then
        actual := sqlstate;
    end;
    if actual is distinct from expected then
        raise exception 'Expected %, got % for %', expected, actual, left(statement, 240);
    end if;
end;
$$;

do $$
declare
    sender constant uuid := '00000000-0000-4000-8000-0000000000a1';
    receiver constant uuid := '00000000-0000-4000-8000-0000000000a2';
    unrelated constant uuid := '00000000-0000-4000-8000-0000000000a3';
    source_device constant uuid := '00000000-0000-4000-8000-0000000000b1';
    destination_device constant uuid := '00000000-0000-4000-8000-0000000000b2';
    file_id constant uuid := '00000000-0000-4000-8000-0000000000c1';
    prefix constant text := concat_ws('/', sender, source_device, receiver, destination_device, file_id) || '/';
    claim constant text := 'insert into public.n4tsuclip_files (owner,device,recipient,target,message,total,manifest) values ';
    file_values constant text := format('(%L,%L,%L,%L,%L,3,%L)',
        sender, source_device, receiver, destination_device, file_id, 'ZmFrZQ==');
    add_part constant text := 'insert into storage.objects (bucket_id,name) values (''n4tsuclip-files'',%L)';
    file_filter constant text := format(' where message = %L', file_id);
    part_filter constant text := format(' where bucket_id = ''n4tsuclip-files'' and name like %L', prefix || '%');
    ready constant text := 'update public.n4tsuclip_files set ready = true' || file_filter;
    acknowledge constant text := 'update public.n4tsuclip_files set receipt = repeat(''a'', 64)' || file_filter;
    invalid_name text;
begin
    if not exists (
        select 1 from storage.buckets where id = 'n4tsuclip-files' and not public
        and file_size_limit = 4194320 and allowed_mime_types = array['application/octet-stream']
    ) then
        raise exception 'Wrong file bucket settings';
    end if;
    insert into auth.users (id) values (sender), (receiver), (unrelated);
    -- This fixture represents a link that predates storage relay support.
    insert into public.n4tsuclip_links (owner, device, recipient, target)
        values (sender, source_device, receiver, destination_device);

    set local role authenticated;
    perform set_config('request.jwt.claim.sub', sender::text, true);
    if (select storage_relay from public.n4tsuclip_links where owner = sender) is distinct from false then
        raise exception 'The capability must default to false';
    end if;
    update public.n4tsuclip_links set storage_relay = true where owner = sender;
    if not found then
        raise exception 'The owner could not enable its capability';
    end if;
    perform pg_temp.expect_sql(
        'update public.n4tsuclip_links set device = gen_random_uuid()', '42501');
    perform pg_temp.expect_sql(claim || file_values, '42501');
    perform pg_temp.expect_sql(format(add_part, prefix || '0'), '42501');

    perform set_config('request.jwt.claim.sub', receiver::text, true);
    update public.n4tsuclip_links set storage_relay = false where owner = sender;
    if found or (select storage_relay from public.n4tsuclip_links where owner = sender) is distinct from true then
        raise exception 'The recipient could modify the sender capability';
    end if;
    insert into public.n4tsuclip_links (owner, device, recipient, target, storage_relay)
        values (receiver, destination_device, sender, source_device, true);
    perform pg_temp.expect_sql(claim || file_values, '42501');

    perform set_config('request.jwt.claim.sub', sender::text, true);
    perform pg_temp.expect_sql(
        format('update public.n4tsuclip_links set storage_relay = false where owner = %L', sender), '1');
    perform set_config('request.jwt.claims', '{"is_anonymous":true}', true);
    perform pg_temp.expect_sql(claim || file_values, '42501');
    perform set_config('request.jwt.claims', '{}', true);
    perform pg_temp.expect_sql('insert into public.n4tsuclip_files (ready) values (true)', '42501');
    perform pg_temp.expect_sql('insert into public.n4tsuclip_files (receipt) values (repeat(''a'',64))', '42501');
    perform pg_temp.expect_sql(claim || replace(file_values, ',3,', ',17,'), '23514');
    perform pg_temp.expect_sql(claim || replace(file_values, 'ZmFrZQ==', '%%%='), '23514');
    perform pg_temp.expect_sql(claim || replace(file_values, 'ZmFrZQ==', repeat('A', 11004)), '23514');
    execute claim || file_values;
    if not exists (select 1 from public.n4tsuclip_files where message = file_id and not n4tsuclip_files.ready
                   and receipt is null and created_at is not null) then
        raise exception 'The sender could not see the pending claim with its defaults';
    end if;
    perform pg_temp.expect_sql(
        'update public.n4tsuclip_files set manifest = ''AAAA''' || file_filter, '42501');
    perform pg_temp.expect_sql(acknowledge, '42501');
    perform pg_temp.expect_sql('update public.n4tsuclip_files set ready = false' || file_filter, '42501');

    foreach invalid_name in array array[
        'not-a-path', replace(prefix, source_device::text, 'not-a-uuid') || '0',
        replace(prefix, file_id::text, gen_random_uuid()::text) || '0',
        prefix || '0/extra', prefix || '-1', prefix || '00', prefix || '3', prefix || repeat('9', 40)
    ] loop
        perform pg_temp.expect_sql(format(add_part, invalid_name), '42501');
    end loop;
    perform set_config('storage.operation', 'storage.object.sign_upload_url', true);
    perform pg_temp.expect_sql(format(add_part, prefix || '0'), '42501');
    perform set_config('storage.operation', 'storage.object.upload', true);
    perform pg_temp.expect_sql(format(add_part, prefix || '0') || ' returning name', '1');
    perform pg_temp.expect_sql(format(add_part, prefix || '1'), '1');
    perform pg_temp.expect_sql('select 1 from storage.objects' || part_filter, '2');
    perform pg_temp.expect_sql('delete from public.n4tsuclip_files' || file_filter, '23514');
    perform pg_temp.expect_sql(
        'update storage.objects set name = name || ''-changed''' || part_filter, '0');
    perform pg_temp.expect_sql(
        'delete from storage.objects' || part_filter || ' and name like ''%/1'' returning name', '1');
    perform set_config('storage.operation', 'storage.object.sign', true);
    perform pg_temp.expect_sql('select 1 from storage.objects' || part_filter, '0');
    perform set_config('storage.operation', '', true);

    perform set_config('request.jwt.claim.sub', receiver::text, true);
    perform pg_temp.expect_sql('select 1 from public.n4tsuclip_files' || file_filter, '0');
    perform pg_temp.expect_sql('select 1 from storage.objects' || part_filter, '0');
    perform pg_temp.expect_sql('delete from storage.objects' || part_filter || ' returning name', '0');
    perform pg_temp.expect_sql('delete from public.n4tsuclip_files' || file_filter, '0');
    perform pg_temp.expect_sql(acknowledge, '0');
    perform pg_temp.expect_sql(ready, '0');
    perform pg_temp.expect_sql(format(add_part, prefix || '1'), '42501');
    delete from public.n4tsuclip_links where owner = receiver;

    perform set_config('request.jwt.claim.sub', sender::text, true);
    perform pg_temp.expect_sql(format(add_part, prefix || '1'), '42501');
    perform set_config('request.jwt.claim.sub', receiver::text, true);
    insert into public.n4tsuclip_links (owner, device, recipient, target)
        values (receiver, destination_device, sender, source_device);

    perform set_config('request.jwt.claim.sub', sender::text, true);
    perform pg_temp.expect_sql(format(add_part, prefix || '1'), '1');
    perform pg_temp.expect_sql(format(add_part, prefix || '2'), '1');
    perform pg_temp.expect_sql(ready, '1');
    perform pg_temp.expect_sql(acknowledge, '0');
    delete from storage.objects where name = prefix || '2' and bucket_id = 'n4tsuclip-files';
    if not found then
        raise exception 'The sender could not remove a ready object';
    end if;
    perform pg_temp.expect_sql(format(add_part, prefix || '2'), '42501');
    delete from public.n4tsuclip_links where owner = sender and recipient = receiver;

    reset role;
    update public.n4tsuclip_files set created_at = now() - interval '30 days' where message = file_id;
    set local role authenticated;

    perform set_config('request.jwt.claim.sub', unrelated::text, true);
    perform pg_temp.expect_sql('select 1 from public.n4tsuclip_files' || file_filter, '0');
    perform pg_temp.expect_sql('select 1 from storage.objects' || part_filter, '0');
    perform pg_temp.expect_sql('delete from public.n4tsuclip_files' || file_filter, '0');
    perform pg_temp.expect_sql('delete from storage.objects' || part_filter || ' returning name', '0');
    perform pg_temp.expect_sql(acknowledge, '0');
    perform pg_temp.expect_sql(format(add_part, prefix || '2'), '42501');

    set local role anon;
    perform set_config('request.jwt.claim.sub', '', true);
    perform pg_temp.expect_sql('select 1 from public.n4tsuclip_files' || file_filter, '42501');
    perform pg_temp.expect_sql('select 1 from storage.objects' || part_filter, '0');
    perform pg_temp.expect_sql(format(add_part, prefix || '2'), '42501');

    set local role authenticated;
    perform set_config('request.jwt.claim.sub', receiver::text, true);
    perform set_config('request.jwt.claims', '{"is_anonymous":true}', true);
    perform pg_temp.expect_sql('select 1 from public.n4tsuclip_files' || file_filter, '0');
    perform pg_temp.expect_sql('select 1 from storage.objects' || part_filter, '0');
    perform set_config('request.jwt.claims', '{}', true);
    perform pg_temp.expect_sql('select 1 from public.n4tsuclip_files' || file_filter, '1');
    perform pg_temp.expect_sql('select 1 from storage.objects' || part_filter, '2');
    perform pg_temp.expect_sql('update public.n4tsuclip_files set ready = false' || file_filter, '42501');
    perform pg_temp.expect_sql(
        'update public.n4tsuclip_files set receipt = ''bad''' || file_filter, '23514');
    perform pg_temp.expect_sql(acknowledge, '1');
    perform pg_temp.expect_sql(
        'update public.n4tsuclip_files set receipt = repeat(''b'',64)' || file_filter, '0');
    perform pg_temp.expect_sql('delete from public.n4tsuclip_files' || file_filter, '23514');
    perform pg_temp.expect_sql('delete from storage.objects' || part_filter || ' returning name', '2');
    perform pg_temp.expect_sql('delete from public.n4tsuclip_files' || file_filter, '1');

    perform set_config('request.jwt.claim.sub', sender::text, true);
    insert into public.n4tsuclip_links (owner, device, recipient, target) values
        (sender, source_device, sender, destination_device),
        (sender, destination_device, sender, source_device);
    execute claim || replace(file_values, receiver::text, sender::text);
    perform pg_temp.expect_sql(
        'update public.n4tsuclip_files set ready = true, receipt = repeat(''a'',64)' || file_filter, '42501');
    perform pg_temp.expect_sql(ready, '1');
    perform pg_temp.expect_sql(ready, '42501');
    perform pg_temp.expect_sql(acknowledge, '1');
    perform pg_temp.expect_sql('delete from public.n4tsuclip_files' || file_filter, '1');
end;
$$;

rollback;
