# r2e-core bean graph — mutant follow-up (2026-11-30)

Re-run in place over the old missed mutants of `beans/*.rs` and
`decorators/decorator.rs` (`--test di`).

## Killed

Registry hook queues (scheduled sources, event subscribers, services,
decorator fills: one hook per type, drained once, insertion order),
`is_pinned`, `DecoSlot`/`SharedDecoSlot` fill and clone semantics,
`Decorate::decorate`, the panic-hook slot reaching plugins,
`BeanError::source`, lazy-bean reuse across a dev-reload cycle, cycle
reporting by name, and a default followed by two plain registrations
(`overridable_indices_to_remove` `&&`→`||`).

## Removed instead of killed

- `find_cycle` is a walk along the first unsorted dependency: after a
  stalled Kahn sort every unsorted node has one, so the old DFS never
  backtracked and its `DONE` arm and fallback were dead.
- `duplicate_error` no longer checks `owners.len() > 1`: each plugin install
  pushes one owner with its one group node, so a duplicated group node always
  has two.
- `RegMeta` is split: `RegKey` (type id + overridable) for alternative
  resolution, `RegMeta` (type id, name, deps) for the sort. Lazy
  registrations are never sorted and fingerprint snapshots are never
  deduplicated, so their unused methods (and mutants) are gone.

## Equivalent, left missed

- `plugin_nodes.rs` `build_version` arithmetic (`^`→`|`/`&`, `+`→`*`):
  plugin nodes are volatile and rebuilt every cycle whatever their version.
- `DecoSlot::clone` → `Default::default()`: `Default` is the empty slot that
  `clone` builds.
