-- Run against a disposable database with all Online migrations applied.
begin;

insert into auth.users (id) values
    ('00000000-0000-4000-8000-000000000001'),
    ('00000000-0000-4000-8000-000000000002'),
    ('00000000-0000-4000-8000-000000000003');

set local role authenticated;
select set_config('request.jwt.claim.sub', '00000000-0000-4000-8000-000000000001', true);
insert into public.n4tsuclip_links (owner, device, recipient, target) values
    ('00000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-000000000011',
     '00000000-0000-4000-8000-000000000002', '00000000-0000-4000-8000-000000000012');

do $$
begin
    begin
        insert into public.n4tsuclip_removals (owner, device, recipient, target, message, data) values
            ('00000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-000000000011',
             '00000000-0000-4000-8000-000000000002', '00000000-0000-4000-8000-000000000012',
             '00000000-0000-4000-8000-000000000021', repeat('a', 96));
        raise exception 'A one-way pair could send a removal';
    exception when insufficient_privilege then
        null;
    end;
end $$;

select set_config('request.jwt.claim.sub', '00000000-0000-4000-8000-000000000002', true);
insert into public.n4tsuclip_links (owner, device, recipient, target) values
    ('00000000-0000-4000-8000-000000000002', '00000000-0000-4000-8000-000000000012',
     '00000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-000000000011');

select set_config('request.jwt.claim.sub', '00000000-0000-4000-8000-000000000001', true);
insert into public.n4tsuclip_removals (owner, device, recipient, target, message, data) values
    ('00000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-000000000011',
     '00000000-0000-4000-8000-000000000002', '00000000-0000-4000-8000-000000000012',
     '00000000-0000-4000-8000-000000000021', repeat('a', 96));

do $$
begin
    update public.n4tsuclip_removals set receipt = repeat('a', 64);
    if found then raise exception 'The sender could acknowledge a removal'; end if;
    delete from public.n4tsuclip_removals;
    if found then raise exception 'The sender could delete a pending removal'; end if;
end $$;

reset role;
update public.n4tsuclip_removals set created_at = now() - interval '1 year';
do $$
begin
    execute (select command from cron.job where jobname = 'n4tsuclip-mail-retention');
    if not exists (select 1 from public.n4tsuclip_removals) then
        raise exception 'Ordinary relay retention expired a pending removal';
    end if;
end $$;

set local role authenticated;
select set_config('request.jwt.claim.sub', '00000000-0000-4000-8000-000000000003', true);
do $$
begin
    if exists (select 1 from public.n4tsuclip_removals) then
        raise exception 'An unrelated account could read a removal';
    end if;
    update public.n4tsuclip_removals set receipt = repeat('a', 64);
    if found then raise exception 'An unrelated account could acknowledge a removal'; end if;
end $$;

select set_config('request.jwt.claim.sub', '00000000-0000-4000-8000-000000000002', true);
select set_config('request.jwt.claims', '{"is_anonymous":true}', true);
do $$
begin
    if exists (select 1 from public.n4tsuclip_removals) then
        raise exception 'An anonymous session could read a removal';
    end if;
end $$;

select set_config('request.jwt.claims', '{}', true);
do $$
begin
    update public.n4tsuclip_removals set receipt = repeat('a', 64);
    if not found then raise exception 'The recipient could not acknowledge a removal'; end if;
    update public.n4tsuclip_removals set receipt = repeat('b', 64);
    if found then raise exception 'The recipient could replace an acknowledgment'; end if;
    delete from public.n4tsuclip_removals;
    if found then raise exception 'The recipient could delete the sender''s receipt'; end if;
    begin
        update public.n4tsuclip_removals set data = repeat('b', 96);
        raise exception 'The recipient could replace the instruction';
    exception when insufficient_privilege then
        null;
    end;
end $$;

select set_config('request.jwt.claim.sub', '00000000-0000-4000-8000-000000000001', true);
do $$
begin
    delete from public.n4tsuclip_removals where receipt = repeat('a', 64);
    if not found then raise exception 'The sender could not clear an acknowledged removal'; end if;
end $$;

rollback;
