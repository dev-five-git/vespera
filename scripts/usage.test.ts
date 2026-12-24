// The usage text of a script is its header comment. The ones that cut it out by
// line numbers lose the end of it as soon as the comment grows.
import { readFileSync } from 'node:fs'
import { join } from 'node:path'

import { describe, expect, it } from 'bun:test'

// On a Windows PATH `bash` can be WSL's, which sees another file system.
const bash =
  process.platform === 'win32'
    ? `${process.env.ProgramFiles}\\Git\\bin\\bash.exe`
    : 'bash'

describe.skipIf(!Bun.which(bash))('the whole header is the usage text', () => {
  it.each([
    ['bench-interleaved.sh', [], 2],
    ['bisect-dep.sh', [], 2],
    ['expand-diff.sh', ['--help'], 0],
    ['jni-bench-interleaved.sh', [], 2],
    ['release-artifacts.sh', [], 2],
    ['sbom.sh', [], 2],
  ] as [string, string[], number][])(
    'of %s',
    (script, args, code) => {
      const path = join(import.meta.dir, script)
      const lines = readFileSync(path, 'utf8').split(/\r?\n/).slice(1)
      const header = lines
        .slice(
          0,
          lines.findIndex((line) => !line.startsWith('#')),
        )
        .map((line) => line.replace(/^# ?/, ''))
      const run = Bun.spawnSync([bash, path, ...args])
      const usage = run.stdout.toString() + run.stderr.toString()
      expect(usage.trimEnd().split(/\r?\n/)).toEqual(header)
      expect(run.exitCode).toBe(code)
    },
    // Git Bash starts a process in up to half a second on a busy machine.
    60_000,
  )
})
