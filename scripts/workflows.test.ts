// Rules of `.github/` that nothing else checks: a broken one shows up only on
// main (a release that waits for too little), as a flake (the Gradle cache) or
// never (a test partition nobody runs).
import {
  chmodSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'

import { YAML } from 'bun'
import { afterAll, describe, expect, it } from 'bun:test'

interface Step {
  name?: string
  id?: string
  uses?: string
  run?: string
  if?: string
  with?: Record<string, unknown>
}
interface Job {
  name?: string
  needs?: string | string[]
  'timeout-minutes'?: number
  container?: unknown
  strategy?: { matrix?: Record<string, unknown> }
  steps: Step[]
}

const root = join(import.meta.dir, '..')
const read = (path: string) =>
  readFileSync(join(root, path), 'utf8').replace(/\r\n/g, '\n')

const workflows = readdirSync(join(root, '.github/workflows'))
  .filter((file) => file.endsWith('.yml'))
  .map((file) => ({ file, text: read(`.github/workflows/${file}`) }))
const jobs = workflows.flatMap(({ file, text }) =>
  Object.entries((YAML.parse(text) as { jobs: Record<string, Job> }).jobs).map(
    ([id, job]) => ({ where: `${file} ${id}`, id, file, job }),
  ),
)
const ci = (id: string) =>
  jobs.find((job) => job.file === 'CI.yml' && job.id === id)!.job
const gradleHomePath = '.github/actions/gradle-home/action.yml'
const gradleHome = (
  YAML.parse(read(gradleHomePath)) as { runs: { steps: Step[] } }
).runs.steps

describe('every workflow', () => {
  it('pins third-party actions to a commit', () => {
    const uses = [
      ...workflows,
      { file: gradleHomePath, text: read(gradleHomePath) },
    ].flatMap(({ file, text }) =>
      [...text.matchAll(/^\s*(?:- )?uses: (.+)$/gm)].map(
        ([, action]) => `${file}: ${action}`,
      ),
    )
    expect(uses.length).toBeGreaterThan(50)
    expect(
      uses.filter((use) => !/: (\.\/\S+|\S+@[0-9a-f]{40} # \S.*)$/.test(use)),
    ).toEqual([])
  })

  it('bounds the time of every job', () => {
    expect(
      jobs.filter(({ job }) => !job['timeout-minutes']).map((job) => job.where),
    ).toEqual([])
  })
})

describe('the release gates', () => {
  const needs = [ci('changepacks').needs!].flat()

  it('are jobs of CI.yml', () => {
    expect(needs.filter((id) => !ci(id))).toEqual([])
  })

  it('are the ones .github/AGENTS.md lists', () => {
    const agents = read('.github/AGENTS.md')
      .replace(/\n# */g, ' ')
      .match(/waits for exactly its `needs:` list: ([a-z0-9, -]+)\./)![1]
    expect(agents.split(', ')).toEqual(needs)
  })

  it('are not among the jobs SECURITY.md says do not gate a release', () => {
    const others = read('SECURITY.md').match(
      /The other gates \(([^)]+)\) do not gate a release/,
    )![1]
    const ids = [...others.matchAll(/`([a-z-]+)`/g)].map((m) => m[1])
    expect(ids.length).toBeGreaterThan(0)
    expect(ids.filter((id) => needs.includes(id))).toEqual([])
    // Existing jobs, so that a renamed gate does not linger here.
    const known = jobs.map(({ id }) => id)
    expect(ids.filter((id) => !known.includes(id))).toEqual([])
  })
})

describe('the Miri partitions', () => {
  it('are all run, so together they are the whole suite', () => {
    const job = ci('miri')
    const parts = job.strategy!.matrix!.part as number[]
    const run = job.steps.find(({ run }) => run?.includes('miri nextest'))!.run!
    expect(run).toContain(
      `--partition count:\${{ matrix.part }}/${parts.length} `,
    )
    expect(parts).toEqual(parts.map((_, index) => index + 1))
  })
})

it('Dependabot updates the pins of every workflow and composite action', () => {
  const { updates } = YAML.parse(read('.github/dependabot.yml'))
  const { directories } = updates.find(
    (update: Record<string, unknown>) =>
      update['package-ecosystem'] === 'github-actions',
  )
  // `/` stands for .github/workflows.
  expect(directories).toEqual(['/', '/.github/actions/*'])
})

describe('the Gradle User Home cache', () => {
  const gradle = /gradlew |gradle-retry\.sh|sbom\.sh|jni-bench-interleaved\.sh/

  it('is what every job that runs Gradle on a runner restores', () => {
    const missing = jobs
      // The re-attest job takes nothing but the released files into account.
      .filter(({ file, job }) => file !== 'reattest.yml' && !job.container)
      .filter(({ job }) => {
        const first = job.steps.findIndex(({ run }) => run && gradle.test(run))
        const setup = job.steps.findIndex(
          ({ uses }) => uses === './.github/actions/gradle-home',
        )
        return first !== -1 && (setup === -1 || setup > first)
      })
    expect(missing.map((job) => job.where)).toEqual([])
    for (const { text } of workflows) {
      expect(text).not.toMatch(/cache: ['"]?gradle|setup-gradle@/)
    }
  })

  it('is saved by one job, on main, after everything in it passed', () => {
    const saves = jobs.flatMap(({ where, job }) =>
      job.steps
        .filter(({ uses }) => uses?.startsWith('actions/cache/save@'))
        .map((step) => ({ where, step, job })),
    )
    expect(saves.map(({ where }) => where)).toEqual(['CI.yml jni-e2e'])
    const [{ step, job }] = saves
    // No status function: `success()` is implied. One leg per OS and arch.
    expect(step.if).toBe(
      "github.ref == 'refs/heads/main' && matrix.java == '17' && " +
        "steps.gradle.outputs.cache-hit != 'true'",
    )
    const last = job.steps.findLastIndex(({ run }) => run?.includes('gradlew '))
    expect(job.steps.indexOf(step)).toBeGreaterThan(last)
    // The paths are part of an entry's identity.
    const restore = gradleHome.find(({ id }) => id === 'restore')!
    expect(step.with!.path).toBe(restore.with!.path)
    expect(step.with!.key).toBe('${{ steps.gradle.outputs.key }}')
  })
})

// The shell of a step, run for real. On a Windows PATH `bash` can be WSL's,
// which sees another file system, so Git's is named.
const bash =
  process.platform === 'win32'
    ? `${process.env.ProgramFiles}\\Git\\bin\\bash.exe`
    : 'bash'
const sandbox = mkdtempSync(join(tmpdir(), 'workflows-test-'))
afterAll(() => rmSync(sandbox, { recursive: true, force: true }))

function sh(cwd: string, script: string, env: Record<string, string> = {}) {
  mkdirSync(cwd, { recursive: true })
  const run = Bun.spawnSync([bash, '-eo', 'pipefail', '-c', script], {
    cwd,
    env: {
      ...process.env,
      // No user or system configuration (hooks, signing, fsmonitor daemon).
      GIT_CONFIG_GLOBAL: '/dev/null',
      GIT_CONFIG_NOSYSTEM: '1',
      GIT_AUTHOR_NAME: 'test',
      GIT_AUTHOR_EMAIL: 'test@example.com',
      GIT_COMMITTER_NAME: 'test',
      GIT_COMMITTER_EMAIL: 'test@example.com',
      ...env,
    },
  })
  const output = run.stdout.toString() + run.stderr.toString()
  if (run.exitCode !== 0) throw new Error(`exit ${run.exitCode}\n${output}`)
  return run.stdout.toString()
}
const write = (path: string, text: string) => {
  mkdirSync(dirname(path), { recursive: true })
  writeFileSync(path, text)
}
const posix = (path: string) => path.replace(/\\/g, '/')
// Git Bash starts a process in up to half a second on a busy machine.
const TIMEOUT = 60_000

describe.skipIf(!Bun.which(bash))('steps', () => {
  it(
    'key the Gradle cache on dependencies, not on our own versions',
    () => {
      const script = gradleHome.find(({ id }) => id === 'key')!.run!
      const repo = join(sandbox, 'key')
      const output = posix(join(sandbox, 'key.out'))
      const key = (version: string, plugin: string) => {
        write(
          join(repo, 'libs/a b/build.gradle.kts'),
          `plugins {\n    id("x") version "${plugin}"\n}\nversion = "${version}"\n`,
        )
        write(output, '')
        sh(repo, `git init -q . && git add -A && ${script}`, {
          GITHUB_OUTPUT: output,
          RUNNER_OS: 'Linux',
          RUNNER_ARCH: 'X64',
        })
        return readFileSync(output, 'utf8')
      }
      const released = key('1.0.0', '1')
      expect(released).toMatch(/^key=gradle-Linux-X64-[0-9a-f]{40}\n$/)
      expect(key('1.1.0', '1')).toBe(released)
      expect(key('1.0.0', '2')).not.toBe(released)
    },
    TIMEOUT,
  )

  it.each([
    ['an open version PR is synced, then CI is dispatched on it', '1.1.0'],
    ['a merged version PR is left alone', '1.0.0'],
  ])(
    '%s',
    (name, branchVersion) => {
      const script = ci('changepacks').steps.find(
        ({ id }) => id === 'sync',
      )!.run!
      const dir = join(sandbox, name.replace(/\W+/g, '-'))
      const tree = join(dir, 'tree')
      const output = join(dir, 'output')
      write(output, '')
      // Records the calls; the real ones need the network.
      for (const tool of ['cargo', 'bun']) {
        write(
          join(dir, 'bin', tool),
          `#!/bin/sh\necho "${tool} $1" >> "$CALLS"\n`,
        )
        chmodSync(join(dir, 'bin', tool), 0o755)
      }
      write(join(dir, 'calls'), '')
      for (const file of [
        'scripts/sync-landing-versions.ts',
        'scripts/check-version-alignment.ts',
        'apps/landing/src/constants/index.ts',
      ]) {
        write(join(tree, file), '')
      }
      const manifest = (version: string) =>
        write(
          join(tree, 'Cargo.toml'),
          `[workspace]\n[workspace.package]\nversion = "${version}"\n`,
        )
      manifest('1.0.0')
      sh(
        tree,
        'git init -q -b main . && git add -A && git commit -qm main && ' +
          'git init -q --bare ../remote && git remote add origin ../remote && ' +
          'git checkout -q -b changepacks/main',
      )
      manifest(branchVersion)
      sh(
        tree,
        'git commit -qam "Update Versions" --allow-empty && ' +
          'git push -q origin main changepacks/main',
      )
      // changepacks leaves its own branch checked out after updating the PR.
      sh(tree, `export PATH="$BIN:$PATH"\n${script}`, {
        BIN:
          process.platform === 'win32'
            ? sh(dir, 'cygpath -u "$PWD/bin"').trim()
            : join(dir, 'bin'),
        CALLS: posix(join(dir, 'calls')),
        GITHUB_OUTPUT: posix(output),
        GITHUB_SHA: sh(tree, 'git rev-parse main').trim(),
        RUNNER_TEMP: posix(join(dir, 'temp')),
      })
      const open = branchVersion !== '1.0.0'
      expect(readFileSync(output, 'utf8')).toBe(open ? 'synced=true\n' : '')
      expect(readFileSync(join(dir, 'calls'), 'utf8')).toMatch(
        open ? /^cargo update\nbun / : /^$/,
      )
    },
    TIMEOUT,
  )
})
