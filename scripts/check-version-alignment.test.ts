import { describe, expect, it } from 'bun:test'

import {
  bumpVersion,
  checkChangepackLog,
  checkDocumentedVersions,
  minorOf,
  parseChangepackLog,
  workspacePackageTable,
} from './check-version-alignment'

describe('workspacePackageTable', () => {
  const versionOf = (cargo: string) =>
    workspacePackageTable(cargo).match(/^version\s*=\s*"([^"]+)"/m)?.[1]

  it('finds the version past an array-valued key', () => {
    const cargo =
      '[workspace.package]\nauthors = ["devfive"]\nversion = "0.8.0"\n\n' +
      '[workspace.dependencies]\nversion = "9.9.9"\n'
    expect(versionOf(cargo)).toBe('0.8.0')
  })

  it('does not read a version from a later table', () => {
    expect(
      versionOf(
        '[workspace.package]\nname = "x"\n[package]\nversion = "1.0.0"\n',
      ),
    ).toBeUndefined()
  })

  it('reads the table at the end of the file and across CRLF', () => {
    expect(versionOf('[workspace.package]\r\nversion = "0.8.0"')).toBe('0.8.0')
  })

  it('is empty without the table', () => {
    expect(workspacePackageTable('[package]\nversion = "1.0.0"\n')).toBe('')
  })
})

describe('parseChangepackLog', () => {
  it('returns the parsed log for valid JSON', () => {
    expect(parseChangepackLog('a.json', '{"note":"fix"}')).toEqual({
      log: { note: 'fix' },
    })
  })

  it('names the file when the text is not JSON', () => {
    const file = 'changepack_log_x.json'
    expect(parseChangepackLog(file, '{"changes":')).toEqual({
      error: `${file}: not valid JSON`,
    })
  })
})

describe('checkChangepackLog', () => {
  const valid = {
    changes: { 'crates/vespera/Cargo.toml': 'Patch' },
    note: 'fix',
    date: '2026-11-20T00:00:00.000Z',
  }

  it('accepts a complete log', () => {
    expect(checkChangepackLog('a.json', valid)).toEqual([])
  })

  it.each([
    [{ ...valid, date: undefined }, 'a.json: missing or invalid "date" string'],
    [{ ...valid, note: 1 }, 'a.json: missing or invalid "note" string'],
    [{ ...valid, changes: [] }, 'a.json: missing or invalid "changes" object'],
    [{ ...valid, date: 'soon' }, 'a.json: "date" is not a date: soon'],
    [null, 'a.json: not a JSON object'],
  ])('rejects %p', (log, error) => {
    expect(checkChangepackLog('a.json', log)).toEqual([error])
  })
})

describe('checkChangepackLog with packages', () => {
  const packages = ['crates/a/Cargo.toml', 'libs/b/build.gradle.kts']
  const log = (changes: unknown) => ({
    changes,
    note: 'fix',
    date: '2026-11-20T00:00:00.000Z',
  })

  it('accepts every package at one level', () => {
    const changes = {
      'crates/a/Cargo.toml': 'Patch',
      'libs/b/build.gradle.kts': 'Patch',
    }
    expect(checkChangepackLog('a.json', log(changes), packages)).toEqual([])
  })

  it('rejects a log that skips a package', () => {
    expect(
      checkChangepackLog(
        'a.json',
        log({ 'crates/a/Cargo.toml': 'Patch' }),
        packages,
      ),
    ).toEqual([
      'a.json: "changes" must list exactly the 2 packages; ' +
        'missing libs/b/build.gradle.kts',
    ])
  })

  it('rejects a package that is not in the workspace', () => {
    const changes = {
      'crates/a/Cargo.toml': 'Patch',
      'libs/b/build.gradle.kts': 'Patch',
      'crates/z/Cargo.toml': 'Patch',
    }
    expect(checkChangepackLog('a.json', log(changes), packages)).toEqual([
      'a.json: "changes" must list exactly the 2 packages; ' +
        'unknown crates/z/Cargo.toml',
    ])
  })

  it('rejects packages bumped by different levels', () => {
    const changes = {
      'crates/a/Cargo.toml': 'Patch',
      'libs/b/build.gradle.kts': 'Minor',
    }
    expect(checkChangepackLog('a.json', log(changes), packages)).toEqual([
      'a.json: packages bump by different levels (Patch, Minor); ' +
        'every package needs the same level',
    ])
  })

  it('reports an empty changes object once', () => {
    expect(checkChangepackLog('a.json', log({}), packages)).toEqual([
      'a.json: "changes" must list exactly the 2 packages; ' +
        'missing crates/a/Cargo.toml, libs/b/build.gradle.kts',
    ])
  })

  it('does not repeat the uniformity check when changes is not an object', () => {
    expect(checkChangepackLog('a.json', log([]), packages)).toEqual([
      'a.json: missing or invalid "changes" object',
    ])
  })

  it('skips the uniformity check without a package list', () => {
    const changes = {
      'crates/a/Cargo.toml': 'Patch',
      'libs/b/build.gradle.kts': 'Minor',
    }
    expect(checkChangepackLog('a.json', log(changes))).toEqual([])
  })
})

describe('minorOf', () => {
  it.each([
    ['0.6', '0.6'],
    ['0.6.0', '0.6'],
    ['0.6.12', '0.6'],
    ['1.10.3-rc.1', '1.10'],
    [' 0.6 ', '0.6'],
  ])('%s -> %s', (version, expected) => {
    expect(minorOf(version)).toBe(expected)
  })

  it.each(['', '0', 'latest', '0.x', 'v0.6'])('rejects %p', (version) => {
    expect(minorOf(version)).toBeNull()
  })
})

describe('bumpVersion', () => {
  it.each([
    ['0.5.0', 'none', '0.5.0'],
    ['0.5.3', 'Patch', '0.5.4'],
    ['0.5.3', 'Minor', '0.6.0'],
    ['0.5.3', 'Major', '1.0.0'],
  ] as const)('%s + %s -> %s', (version, level, expected) => {
    expect(bumpVersion(version, level)).toBe(expected)
  })
})

describe('checkDocumentedVersions', () => {
  const docs = (version: string, bridge = `${version}.0`) => ({
    VESPERA_VERSION: version,
    VESPERA_BRIDGE_VERSION: bridge,
  })

  it('accepts the pending release line', () => {
    expect(checkDocumentedVersions(docs('0.6'), '0.5.0', 'Minor')).toEqual([])
  })

  it('accepts the current release line while a bump is pending', () => {
    expect(checkDocumentedVersions(docs('0.5'), '0.5.0', 'Minor')).toEqual([])
  })

  it('accepts any patch of the documented minor', () => {
    expect(
      checkDocumentedVersions(docs('0.6', '0.6.0'), '0.6.4', 'Patch'),
    ).toEqual([])
  })

  it('rejects a stale minor', () => {
    const errors = checkDocumentedVersions(docs('0.4'), '0.5.0', 'Minor')
    expect(errors).toHaveLength(2)
    expect(errors[0]).toContain('VESPERA_VERSION = "0.4"')
    expect(errors[0]).toContain('expected 0.5 or 0.6')
  })

  it('rejects a minor ahead of the release without a pending bump', () => {
    const errors = checkDocumentedVersions(docs('0.7'), '0.6.0', 'none')
    expect(errors).toHaveLength(2)
    expect(errors[0]).toContain('expected 0.6;')
  })

  it('rejects a mismatched bridge version only', () => {
    expect(
      checkDocumentedVersions(docs('0.6', '0.5.9'), '0.6.0', 'none'),
    ).toEqual([expect.stringContaining('VESPERA_BRIDGE_VERSION = "0.5.9"')])
  })

  it('rejects values that are not versions', () => {
    expect(
      checkDocumentedVersions({ VESPERA_VERSION: 'latest' }, '0.6.0', 'none'),
    ).toEqual(['landing VESPERA_VERSION = "latest" is not a version'])
  })
})
