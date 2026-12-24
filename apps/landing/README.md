# Vespera landing

The marketing and documentation site for Vespera, built with Next.js 16 (App
Router), React 19 and `@devup-ui/react` (build-time CSS-in-JS). It is the
`apps/landing` workspace of the repository root; use **bun** for everything.

## Getting started

```bash
bun install          # from the repository root (bun workspaces)
cd apps/landing
bun dev              # http://localhost:3000
```

## Layout

- `src/app/` holds only route files (`layout.tsx`, `page.tsx`, route-local
  `_components/`). The documentation pages are `src/app/documentation/[...name]/`
  MDX files, one per side-menu entry (`overview.mdx`, `api.api-3.mdx`, ...).
- `src/components/` holds shared components (header, sheet, search,
  mobile-menu, ...).
- `src/constants/` holds the side-menu definition that drives the
  documentation routes.
- Theme tokens live in `devup.json` and are used as `$token` in style props.
  Style with devup-ui shorthand props (`bg`, `p`, `w`, `_hover`,
  `[mobile,null,pc]` responsive arrays); do not use `style={{...}}` or
  Tailwind.

## Tests

```bash
bun test             # from apps/landing, or from the repository root
```

Tests live in `src/__tests__/` and run under `bun-test-env-dom` (happy-dom).
`bunfig.toml` preloads `@devup-ui/bun-plugin`, which compiles style props into
class names; without it every `@devup-ui/react` component throws at render.
The same `bunfig.toml` is mirrored at the repository root, so `bun test` works
from either directory.

## Build

```bash
bun run build        # from the repository root, or `bun run build` here
```

`bun dev` and the build first run `script.js`, which writes the search index
(`public/search.json`) from the MDX pages. It is generated output and not
tracked; restart `bun dev` to index an edited page.
