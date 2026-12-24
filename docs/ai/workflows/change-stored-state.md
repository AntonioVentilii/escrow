# Change what survives an upgrade

Deals, disputes, arbitrators and `Config` are stored as Candid and decoded when read. The rules and their
reasons are in [`patterns.md`](../backend/patterns.md#stable-storage-and-upgrades).

1. **A new field** on a stored type is `Option<T>`, and its doc comment says what `None` means for the
   entries written before it.
2. **A new map or cell** takes the next free `MemoryId` at the top of `memory.rs`. Ids are never reused.
3. **A new query that would scan** a map gets an index instead: its keys in `reindex_deal` or
   `reindex_dispute`, its reader next to the others, its clearing in `rebuild_indexes`, and `INDEX_VERSION`
   raised by one so the next upgrade fills it.
4. **Test the upgrade**: write entries, upgrade with `PicCanister::upgrade`, read them back, as
   `deals_disputes_and_arbitrators_survive_an_upgrade_and_the_sweep_still_runs` does.
5. **A record that stops a second payment** also gets a line in `types/stored_tests.rs`, with the bytes the
   released code writes. An upgrade does not stop when such a record is lost.
6. **A change the old entries cannot decode** needs a reinstall, which wipes every deal: ask the owner.
7. Add the accessor or the index to [`reusability.md`](../reusability.md#storage-memoryrs).
