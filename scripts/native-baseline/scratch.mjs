import { spawnSync } from 'node:child_process'
import { createHash } from 'node:crypto'
import { mkdir, mkdtemp, readFile, rm } from 'node:fs/promises'
import { join } from 'node:path'
import { fileURLToPath } from 'node:url'

export const repository = fileURLToPath(new URL('../../', import.meta.url))
export const baseline = '7420211d00fdea70c83a4acdb733d28997bb3b28'
export const reports = join(repository, 'tests/native-baseline/test-results')
export const sha256 = (bytes) => createHash('sha256').update(bytes).digest('hex')

export function run(command, args, options = {}) {
  const result = spawnSync('rtk', ['proxy', command, ...args], { cwd: repository, encoding: 'utf8', ...options })
  if (result.error) throw result.error
  if (result.status !== 0) throw new Error(`${command} exited ${result.status ?? result.signal}`)
  return result.stdout
}

export async function privateDirectory(prefix) {
  await mkdir(reports, { recursive: true })
  return mkdtemp(join(reports, prefix))
}

export async function archiveLegacy(directory) {
  const source = join(directory, 'legacy')
  const archive = join(directory, 'legacy.tar')
  await mkdir(source, { mode: 0o700 })
  const tree = run('git', ['rev-parse', `${baseline}^{tree}`]).trim()
  run('git', ['archive', '--format=tar', '-o', archive, baseline])
  const archiveSha256 = sha256(await readFile(archive))
  run('tar', ['-xf', archive, '-C', source])
  await rm(archive)
  return { source, tree, archiveSha256 }
}

export async function candidateFiles() {
  const scope = ['tests/native-baseline', 'scripts/native-baseline', 'docs/native-baseline.md']
  const paths = run('git', ['ls-files', '--cached', '--others', '--exclude-standard', '-z', '--', ...scope])
    .split('\0')
    .filter(Boolean)
    .sort()
  return Promise.all(paths.map(async (file) => ({ file, sha256: sha256(await readFile(join(repository, file))) })))
}
