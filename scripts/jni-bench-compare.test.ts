import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { describe, expect, it } from 'bun:test'

import {
  evaluate,
  incompleteModes,
  isRegression,
  median,
  missingOnHead,
  pairedChanges,
  parseRound,
  parseThreshold,
  renderMarkdown,
} from './jni-bench-compare'

const T = { mean: 0.3, lower: 0.2 }

describe('median', () => {
  it.each([
    [[3], 3],
    [[5, 1, 3], 3],
    [[4, 1, 3, 2], 2.5],
  ])('%p -> %p', (values, expected) => {
    expect(median(values)).toBe(expected)
  })
})

describe('pairedChanges', () => {
  it('pairs round i with round i and skips incomplete rounds', () => {
    expect(
      pairedChanges([100, 200, undefined, 100], [110, 100, 50, 150]),
    ).toEqual([0.1, -0.5, 0.5])
  })
})

describe('isRegression', () => {
  it.each<[string, number[], boolean]>([
    ['every round well above both limits', [0.35, 0.4, 0.45, 0.32, 0.5], true],
    [
      'median above +30% but one round below +20%',
      [0.35, 0.4, 0.45, 0.1, 0.5],
      false,
    ],
    [
      'every round above +20% but median below +30%',
      [0.21, 0.25, 0.28, 0.22, 0.4],
      false,
    ],
    ['improvement', [-0.2, -0.1, -0.3, -0.15, -0.05], false],
    ['no data', [], false],
  ])('%s', (_name, changes, expected) => {
    expect(isRegression(changes, T)).toBe(expected)
  })
})

describe('boundary at the limit', () => {
  it('a head exactly +30% slower in every round does not fail', () => {
    const changes = pairedChanges(
      [1000, 1000, 1000, 1000, 1000],
      [1300, 1300, 1300, 1300, 1300],
    )
    expect(changes).toEqual([0.3, 0.3, 0.3, 0.3, 0.3])
    expect(isRegression(changes, T)).toBe(false)
  })

  it('a head just above +30% still fails', () => {
    const changes = pairedChanges(
      [1000, 1000, 1000, 1000, 1000],
      [1301, 1301, 1301, 1301, 1301],
    )
    expect(isRegression(changes, T)).toBe(true)
  })
})

describe('parseRound', () => {
  it('accepts raw RESULT lines and plain pairs, ignores noise', () => {
    const r = parseRound(
      'RESULT sync_get 2900\nnoise line here\ndirect_get 2100\r\nRESULT exp_get 1.2E4\n\n',
    )
    expect([...r.entries()]).toEqual([
      ['sync_get', 2900],
      ['direct_get', 2100],
      ['exp_get', 12000],
    ])
  })
})

describe('evaluate', () => {
  const round = (sync: number, direct: number) =>
    new Map([
      ['sync_get', sync],
      ['direct_get', direct],
    ])

  it('flags only the mode that regressed in every round', () => {
    const base = [round(1000, 1000), round(1000, 1000), round(1000, 1000)]
    const head = [round(1500, 1050), round(1400, 900), round(1600, 1000)]
    const verdicts = evaluate(base, head, T)
    const byMode = Object.fromEntries(
      verdicts.map((v) => [v.mode, v.regressed]),
    )
    expect(byMode).toEqual({ sync_get: true, direct_get: false })
    expect(renderMarkdown(verdicts, T)).toContain(
      '| `sync_get` | 1000 | 1500 | +50.00% | +40.00% |',
    )
  })

  it('ignores a mode present on one side only', () => {
    const verdicts = evaluate([new Map([['a', 1]])], [new Map([['b', 2]])], T)
    expect(verdicts).toEqual([])
  })

  it('reports a base-only mode as missing on the head (not gated)', () => {
    const base = [round(1000, 1000), round(1000, 1000)]
    const head = [new Map([['sync_get', 1000]]), new Map([['sync_get', 1000]])]
    expect(missingOnHead(base, head)).toEqual(['direct_get'])
    expect(missingOnHead(base, base)).toEqual([])
    // a head-only mode is a new benchmark, not a vanished one
    expect(missingOnHead(head, base)).toEqual([])
    // a head that produced no rounds at all reports every base mode
    expect(missingOnHead(base, [])).toEqual(['direct_get', 'sync_get'])
  })
})

describe('incompleteModes', () => {
  const round = (sync: number, direct: number) =>
    new Map([
      ['sync_get', sync],
      ['direct_get', direct],
    ])

  it('flags a base mode that the head reports in fewer rounds', () => {
    const base = Array.from({ length: 5 }, () => round(1000, 1000))
    // `direct_get` only in head round 1: a single-sample gate would be silent.
    const head = [
      new Map([
        ['sync_get', 1350],
        ['direct_get', 1350],
      ]),
      ...Array.from({ length: 4 }, () => new Map([['sync_get', 1350]])),
    ]
    expect(incompleteModes(base, head)).toEqual(['direct_get'])
    // the same mode in every round is complete, and so is a head-only mode
    const full = Array.from(
      { length: 5 },
      () =>
        new Map([
          ['sync_get', 1350],
          ['direct_get', 1350],
          ['new_mode', 1],
        ]),
    )
    expect(incompleteModes(base, full)).toEqual([])
  })

  it('flags a round missing on one side for every base mode', () => {
    const base = Array.from({ length: 5 }, () => round(1000, 1000))
    const head = Array.from({ length: 3 }, () => round(1000, 1000))
    expect(incompleteModes(base, head)).toEqual(['direct_get', 'sync_get'])
  })
})

describe('parseThreshold', () => {
  it.each([
    [undefined, 0.3],
    ['0.25', 0.25],
    [' 1 ', 1],
    ['0', 0],
    ['30%', undefined],
    ['abc', undefined],
    ['', 0.3],
    ['-0.1', undefined],
    ['Infinity', undefined],
  ])('%p -> %p', (raw, expected) => {
    expect(parseThreshold(raw, 0.3)).toBe(expected)
  })
})

/** Runs the gate's CLI over a results dir with the given (base, head) rounds. */
function runGate(
  sides: { base: string[]; head: string[] },
  summary?: string,
): number {
  const dir = mkdtempSync(join(tmpdir(), 'jni-bench-compare-'))
  try {
    sides.base.forEach((text, i) =>
      writeFileSync(join(dir, `base-${i + 1}.txt`), text),
    )
    sides.head.forEach((text, i) =>
      writeFileSync(join(dir, `head-${i + 1}.txt`), text),
    )
    const script = join(import.meta.dir, 'jni-bench-compare.ts')
    // The CI job's step summary is stripped so a test run never appends to it
    // (R97-MR8-L1); only an explicitly given summary path is written.
    const env: Record<string, string | undefined> = { ...process.env }
    delete env.GITHUB_STEP_SUMMARY
    if (summary) env.GITHUB_STEP_SUMMARY = summary
    const run = Bun.spawnSync([process.execPath, script, dir], {
      env: { ...env, REGRESS_MEAN: '0.3', REGRESS_LOWER: '0.2' },
      stdout: 'ignore',
      stderr: 'ignore',
    })
    return run.exitCode
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
}

describe('gate exit codes', () => {
  it('writes the report only to an explicitly given step summary', () => {
    const dir = mkdtempSync(join(tmpdir(), 'jni-bench-summary-'))
    const summary = join(dir, 'summary.md')
    writeFileSync(summary, '')
    try {
      const both = 'direct_get 1000\nsync_get 1000\n'
      runGate({ base: [both, both], head: [both, both] }, summary)
      expect(readFileSync(summary, 'utf8')).toContain(
        '## JNI dispatch regression gate',
      )
    } finally {
      rmSync(dir, { recursive: true, force: true })
    }
  })

  // Round 29 macrorest-8 S2: unusable results exit 2, a measured regression 1.
  it('exits 2 when a base mode is missing on the head', () => {
    const both = 'direct_get 1000\nsync_get 1000\n'
    const base = [both, both]
    const head = ['sync_get 1000\n', 'sync_get 1000\n']
    expect(runGate({ base, head })).toBe(2)
  })

  it('exits 2 when a mode is not paired in every round', () => {
    const base = ['sync_get 1000\n', 'sync_get 1000\n']
    const head = ['sync_get 1000\n']
    expect(runGate({ base, head })).toBe(2)
  })

  it('exits 1 when every round regresses past the gate', () => {
    const base = ['sync_get 1000\n', 'sync_get 1000\n']
    const head = ['sync_get 2000\n', 'sync_get 2000\n']
    expect(runGate({ base, head })).toBe(1)
  })

  it('exits 0 when nothing regresses', () => {
    const base = ['sync_get 1000\n', 'sync_get 1000\n']
    expect(runGate({ base, head: base })).toBe(0)
  })
})
