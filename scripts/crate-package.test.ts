// Everybody who depends on a crate downloads and unpacks all of its files, and
// rust-analyzer loads every `.rs` file below `src`: a test file in the package
// costs them time for nothing (`exclude` in the root Cargo.toml).
import { join } from 'node:path'

import { expect, it } from 'bun:test'

const CRATES = [
  'vespera',
  'vespera_core',
  'vespera_macro',
  'vespera_inprocess',
  'vespera_jni',
]

it.skipIf(!Bun.which('cargo'))(
  'the published crates hold no test files',
  () => {
    const cargo = Bun.spawnSync(
      ['cargo', 'package', '--list', '--allow-dirty'].concat(
        CRATES.flatMap((crate) => ['-p', crate]),
      ),
      { cwd: join(import.meta.dir, '..') },
    )
    const files = cargo.stdout.toString().replaceAll('\\', '/').split(/\r?\n/)

    expect(
      files.filter((file) => file === 'src/lib.rs'),
      cargo.stderr.toString(),
    ).toHaveLength(CRATES.length)
    expect(
      files.filter((file) =>
        /(^|\/)(benches|snapshots|tests)\/|(^|[/_])tests(_\w+)?\.rs$|AGENTS|CLAUDE/.test(
          file,
        ),
      ),
    ).toEqual([])
  },
  60_000,
)
