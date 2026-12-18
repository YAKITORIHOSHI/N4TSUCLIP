-- Run against a disposable database with the migration applied.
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
        insert into public.n4tsuclip_mail (owner, device, recipient, target, message, part, total, data) values
            ('00000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-000000000011',
             '00000000-0000-4000-8000-000000000002', '00000000-0000-4000-8000-000000000012',
             '00000000-0000-4000-8000-000000000021', -1, 1, '');
        raise exception 'Accepted an Online message before mutual pairing';
    exception when insufficient_privilege then
        null;
    end;
end $$;

select set_config('request.jwt.claim.sub', '00000000-0000-4000-8000-000000000002', true);
insert into public.n4tsuclip_links (owner, device, recipient, target) values
    ('00000000-0000-4000-8000-000000000002', '00000000-0000-4000-8000-000000000012',
     '00000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-000000000011');

select set_config('request.jwt.claim.sub', '00000000-0000-4000-8000-000000000001', true);
insert into public.n4tsuclip_mail (owner, device, recipient, target, message, part, total, data) values
    ('00000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-000000000011',
     '00000000-0000-4000-8000-000000000002', '00000000-0000-4000-8000-000000000012',
     '00000000-0000-4000-8000-000000000021', 0, 1, repeat('a', 24)),
    ('00000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-000000000011',
     '00000000-0000-4000-8000-000000000002', '00000000-0000-4000-8000-000000000012',
     '00000000-0000-4000-8000-000000000021', -1, 1, '');

do $$
begin
    update public.n4tsuclip_mail set receipt = repeat('a', 64) where part = -1;
    if found then
        raise exception 'The sender could acknowledge its own message';
    end if;
end $$;

select set_config('request.jwt.claim.sub', '00000000-0000-4000-8000-000000000003', true);
do $$
begin
    if exists (select 1 from public.n4tsuclip_mail) or exists (select 1 from public.n4tsuclip_links) then
        raise exception 'An unrelated account could read relay data';
    end if;
    begin
        insert into public.n4tsuclip_links (owner, device, recipient, target) values
            ('00000000-0000-4000-8000-000000000001', '00000000-0000-4000-8000-000000000019',
             '00000000-0000-4000-8000-000000000002', '00000000-0000-4000-8000-000000000012');
        raise exception 'An unrelated account forged a link';
    exception when insufficient_privilege then
        null;
    end;
end $$;

select set_config('request.jwt.claim.sub', '00000000-0000-4000-8000-000000000002', true);
do $$
begin
    if (select count(*) from public.n4tsuclip_mail) <> 2 then
        raise exception 'The recipient could not see its message';
    end if;
    update public.n4tsuclip_mail set receipt = repeat('a', 64) where part = -1;
    if not found then
        raise exception 'The recipient could not post its receipt';
    end if;
    begin
        update public.n4tsuclip_mail set data = 'tampered' where part = 0;
        raise exception 'The recipient could change the encrypted payload';
    exception when insufficient_privilege then
        null;
    end;
end $$;

set local role anon;
do $$
begin
    begin
        perform 1 from public.n4tsuclip_mail;
        raise exception 'An anonymous caller could access the relay';
    exception when insufficient_privilege then
        null;
    end;
end $$;

rollback;
