# ADR-0025 · Per-Browser Website Rules: Browser Overrides Take Precedence Over Global Rules

- **Date**: 2026-12-20
- **Status**: **Accepted**
- **Related**: extends Decision 2 of [ADR-0013](0013-site-category-rules.md) · [ADR-0019](0019-private-category.md)

Website classification rules previously applied uniformly across all browsers. Rules can now be scoped to a single browser, taking precedence over global rules within that browser; existing rules remain active as global rules.

## Resolution Flow

```mermaid
flowchart TD
  A["Browser session<br/>(browser + website)"] --> P{"Nearest global rule<br/>is Private?"}
  P -- Yes --> PR["Private"]
  P -- No --> B{"Browser has a rule for<br/>this host or a parent?"}
  B -- Yes --> BR["Nearest rule for<br/>this browser"]
  B -- No --> G{"Global rule for<br/>this host or a parent?"}
  G -- Yes --> GR["Nearest<br/>global rule"]
  G -- No --> AP["Browser's own category"]
```

An app group marked `private` takes precedence over everything above. One marked `hidden` gives way only to a Private website rule ([ADR-0019](0019-private-category.md)).

| Website | Global rule | Firefox rule | Effective result in Firefox |
| --- | --- | --- | --- |
| `google.com` | None | Media | Media |
| `gemini.google.com` | Coding | None | Media (inherited from Firefox's `google.com`) |
| `bank.example` | Private | Work | Private (global Private cannot be overridden) |

## Decision

- **Scope rules by app group**: per-browser rules attach to an app group rather than a raw process name, so grouped browsers (e.g. Chrome on macOS and Windows) share the same rules.
- **Global Private rules cannot be overridden per browser**: prevents a non-private rule synced from another device from silently resuming recording for a private site.
- **Rules follow app-group changes**: merging groups moves rules to the target group (preserving existing target rules on conflict); splitting a group copies rules to the split-out group.
- **Ensure app group before checking privacy**: privacy rules are resolved via the app group, so capture must assign the process to its group first and fail closed (record nothing) if group creation fails.
- **Plugins see global rules only**: any website marked Private globally or in any individual browser is omitted from plugin listings.

## Alternatives

- **Domain specificity before browser scope**: setting `google.com` in Firefox would still leave subdomains governed by global rules, producing counterintuitive behavior.
- **Fan out global rules into every browser**: updating a global rule would require writing to every browser entry and blur the boundary between inherited global defaults and explicit per-browser overrides.

## Consequences and Compatibility

- **Allowlist ergonomics**: recording a site exclusively in Firefox requires marking it Private in each other browser individually.
- **Query latency**: standalone SQLite benchmarks on synthetic data (300,000 sessions, 35,000 hosts) rose from ~240 ms to ~290 ms.
- **Offline merge edge case**: if device A adds a rule to an old group while offline and device B merges that browser group in the meantime, device A's rule will not take effect after sync (inferred from code; not verified experimentally).
- **Deferred cleanup after startup alias pairing**: if automatic startup grouping brings in a Private rule, historical records for the other group members remain until the next cleanup pass.
- **Mixed-version sync**: requires no schema migration and keeps the sync file format unchanged. Older releases sync per-browser rules without applying them, meaning a site marked Private in only one browser will still be recorded on older versions—this must be called out in the release notes.
- **Irreversible purge**: marking a site Private in a specific browser permanently deletes its existing records for that browser.
