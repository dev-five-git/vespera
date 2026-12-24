# LANDING SITE KNOWLEDGE BASE

> Moved from the root `AGENTS.md` (which stays the source of truth for repository-wide
> conventions). Paths are repository-relative.

## Frontend (`apps/landing`)

Next.js 16 App Router + React 19 + `@devup-ui/react` (build-time CSS-in-JS).
Theme tokens live in `apps/landing/devup.json` and use `$token` syntax in JSX
props only.

- `apps/landing/src/app/` holds **only** route files (`layout.tsx`, `page.tsx`,
  and route-local `_components/`) — shared components live in `src/components/`
  (per devfive-frontend conventions).
- Styling uses devup-ui shorthand props (`bg`, `p`, `w`, `_hover`,
  `[mobile,null,pc]` responsive arrays). Never `style={{...}}` or Tailwind.
- A link needs a box: Chromium's Tab key skips an `a` with `display: contents`.
- The web fonts are subsets (`src/lib/fonts.ts`): a character the site did not
  use before fails `fonts.test.tsx` until the file that holds it is listed.

## TESTS

> **Front tests need the bun preloads.** `bunfig.toml` preloads
> `@devup-ui/bun-plugin` (without it every `@devup-ui/react` component throws
> `Cannot run on the runtime`) and `bun-test-env-dom` (happy-dom + readable HTML
> snapshots). Bun reads `bunfig.toml` only from the CWD, so the file is mirrored
> at the repo root and in `apps/landing/` — `bun test` works from either. The
> devup plugin also resolves `devup.json` / writes `df/` relative to the CWD;
> the root `devup.json` is a one-line `extends` of `apps/landing/devup.json` so
> both runs extract identical classes (the generated `df/` self-ignores).
> Components pulling context from `app/layout.tsx` (e.g. `useHeader`) must be
> wrapped in the same providers inside the test.
