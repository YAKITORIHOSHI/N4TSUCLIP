begin;

create table public.n4tsuclip_links (
    owner uuid not null references auth.users (id) on delete cascade,
    device uuid not null,
    recipient uuid not null references auth.users (id) on delete cascade,
    target uuid not null,
    primary key (owner, device, recipient, target),
    check ((owner, device) <> (recipient, target))
);

create index n4tsuclip_links_recipient_idx on public.n4tsuclip_links (recipient, target);

create table public.n4tsuclip_mail (
    owner uuid not null references auth.users (id) on delete cascade,
    device uuid not null,
    recipient uuid not null references auth.users (id) on delete cascade,
    target uuid not null,
    message uuid not null,
    part smallint not null,
    total smallint not null check (total between 1 and 171),
    data text not null,
    receipt text,
    created_at timestamptz not null default now(),
    primary key (owner, device, recipient, target, message, part),
    check (part >= -1 and part < total),
    check ((part = -1 and data = '') or (part >= 0 and length(data) between 24 and 524312 and receipt is null)),
    check (receipt is null or receipt ~ '^[0-9a-f]{64}$')
);

create index n4tsuclip_mail_recipient_idx on public.n4tsuclip_mail (recipient, target, created_at)
    where part = -1 and receipt is null;
create index n4tsuclip_mail_recipient_fk_idx on public.n4tsuclip_mail (recipient);
create index n4tsuclip_mail_expiry_idx on public.n4tsuclip_mail (created_at);

alter table public.n4tsuclip_links enable row level security;
alter table public.n4tsuclip_mail enable row level security;

revoke all on public.n4tsuclip_links, public.n4tsuclip_mail from public, anon, authenticated;
grant select, insert, delete on public.n4tsuclip_links to authenticated;
grant select, delete on public.n4tsuclip_mail to authenticated;
grant insert (owner, device, recipient, target, message, part, total, data) on public.n4tsuclip_mail to authenticated;
grant update (receipt) on public.n4tsuclip_mail to authenticated;

create policy n4tsuclip_links_read on public.n4tsuclip_links
    for select to authenticated using ((select auth.uid()) in (owner, recipient));
create policy n4tsuclip_links_insert on public.n4tsuclip_links
    for insert to authenticated with check ((select auth.uid()) = owner);
create policy n4tsuclip_links_delete on public.n4tsuclip_links
    for delete to authenticated using ((select auth.uid()) = owner);

create policy n4tsuclip_mail_read on public.n4tsuclip_mail
    for select to authenticated using ((select auth.uid()) in (owner, recipient));
create policy n4tsuclip_mail_insert on public.n4tsuclip_mail
    for insert to authenticated with check (
        (select auth.uid()) = owner
        and exists (
            select 1 from public.n4tsuclip_links mine
            where (mine.owner, mine.device, mine.recipient, mine.target) =
                  (n4tsuclip_mail.owner, n4tsuclip_mail.device, n4tsuclip_mail.recipient, n4tsuclip_mail.target)
        )
        and exists (
            select 1 from public.n4tsuclip_links theirs
            where (theirs.owner, theirs.device, theirs.recipient, theirs.target) =
                  (n4tsuclip_mail.recipient, n4tsuclip_mail.target, n4tsuclip_mail.owner, n4tsuclip_mail.device)
        )
    );
create policy n4tsuclip_mail_ack on public.n4tsuclip_mail
    for update to authenticated
    using ((select auth.uid()) = recipient and part = -1 and receipt is null)
    with check ((select auth.uid()) = recipient and part = -1 and receipt is not null);
create policy n4tsuclip_mail_delete on public.n4tsuclip_mail
    for delete to authenticated using ((select auth.uid()) in (owner, recipient));

-- The device outbox can republish undelivered items after the relay's retention window.
create extension if not exists pg_cron;
select cron.schedule(
    'n4tsuclip-mail-retention',
    '17 * * * *',
    $$delete from public.n4tsuclip_mail where created_at < now() - interval '7 days'$$
);

commit;
