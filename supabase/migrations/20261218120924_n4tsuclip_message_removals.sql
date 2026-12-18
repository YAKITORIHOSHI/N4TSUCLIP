begin;

-- Unlike the message relay, this inbox has no expiration job.
create table public.n4tsuclip_removals (
    owner uuid not null,
    device uuid not null,
    recipient uuid not null,
    target uuid not null,
    message uuid not null,
    data text not null check (
        length(data) between 24 and 256
        and length(data) % 4 = 0
        and data collate "C" ~ '^[A-Za-z0-9+/]+={0,2}$'
    ),
    receipt text check (receipt is null or receipt collate "C" ~ '^[0-9a-f]{64}$'),
    created_at timestamptz not null default now(),
    primary key (owner, device, recipient, target, message)
);

create index n4tsuclip_removals_inbox_idx
    on public.n4tsuclip_removals (recipient, target, created_at, message) where receipt is null;

alter table public.n4tsuclip_removals enable row level security;
revoke all on public.n4tsuclip_removals from public, anon, authenticated;
grant select, delete on public.n4tsuclip_removals to authenticated;
grant insert (owner, device, recipient, target, message, data)
    on public.n4tsuclip_removals to authenticated;
grant update (receipt) on public.n4tsuclip_removals to authenticated;

create policy n4tsuclip_removals_signed_in on public.n4tsuclip_removals
    as restrictive for all to authenticated
    using ((select auth.jwt() ->> 'is_anonymous') is distinct from 'true');

create policy n4tsuclip_removals_read on public.n4tsuclip_removals
    for select to authenticated using (
        (select auth.uid()) = owner
        or (
            (select auth.uid()) = recipient
            and n4tsuclip_private.mutually_paired(owner, device, recipient, target)
        )
    );

create policy n4tsuclip_removals_insert on public.n4tsuclip_removals
    for insert to authenticated with check (
        (select auth.uid()) = owner
        and n4tsuclip_private.mutually_paired(owner, device, recipient, target)
    );

create policy n4tsuclip_removals_acknowledge on public.n4tsuclip_removals
    for update to authenticated
    using ((select auth.uid()) = recipient and receipt is null)
    with check ((select auth.uid()) = recipient and receipt is not null);

create policy n4tsuclip_removals_delete on public.n4tsuclip_removals
    for delete to authenticated
    using ((select auth.uid()) = owner and receipt is not null);

commit;
