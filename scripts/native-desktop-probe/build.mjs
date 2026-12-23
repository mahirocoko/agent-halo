import { execFile } from 'node:child_process'
import { lstat, mkdir, readFile, writeFile } from 'node:fs/promises'
import { join, relative } from 'node:path'
import { promisify } from 'node:util'
import { repository, run, sha256 } from '../native-baseline/scratch.mjs'

const exec = promisify(execFile)
const inputs = [
  'apps/native',
  'apps/desktop/public/mascots/agent-halo-roster',
  'mods/agent-halo.js',
  'hooks/agent-halo-hook.mjs',
]
const preview = 'apps/native/packaging/preview.sh'

export async function writeJson(path, value) {
  await writeFile(path, JSON.stringify(value, null, 2) + '\n', { mode: 0o600 })
}

export async function inventory(root, paths) {
  const files = []
  for (const path of paths) {
    const fullPath = join(root, path)
    const stat = await lstat(fullPath)
    if (!stat.isFile()) throw new Error(`Expected regular input file: ${path}`)
    files.push({ path, executable: Boolean(stat.mode & 0o111), sha256: sha256(await readFile(fullPath)) })
  }
  return { sha256: sha256(JSON.stringify(files)), files }
}

export async function snapshot(directory) {
  const source = join(directory, 'source')
  const paths = [...new Set(run('git', ['ls-files', '-coz', '--exclude-standard', '--', ...inputs])
    .split('\0').filter(Boolean))].sort()
  if (paths.some((path) => path.startsWith('apps/native/target/'))) {
    throw new Error('Native build output appeared in source inventory')
  }
  const candidate = await inventory(repository, paths)
  for (const file of candidate.files) {
    const bytes = await readFile(join(repository, file.path))
    if (sha256(bytes) !== file.sha256) throw new Error(`Input changed while copying: ${file.path}`)
    const path = join(source, file.path)
    await mkdir(join(path, '..'), { recursive: true })
    await writeFile(path, bytes, { mode: file.executable ? 0o700 : 0o600 })
  }
  if ((await inventory(repository, paths)).sha256 !== candidate.sha256) {
    throw new Error('Checkout snapshot changed during capture')
  }
  await writeJson(join(directory, 'candidate.json'), {
    gitHead: run('git', ['rev-parse', 'HEAD']).trim(),
    inventory: candidate,
  })
  return { source, paths }
}

export async function build(directory, source, name) {
  const { env } = process
  const log = join(directory, `${name}-build.log`)
  const command = ['proxy', '/bin/bash', join(source, preview), 'build']
  let result
  try {
    result = await exec('rtk', command, {
      cwd: source,
      env: { PATH: env.PATH, HOME: env.HOME, CARGO_NET_OFFLINE: 'true' },
      timeout: 600_000,
      maxBuffer: 16 * 1024 * 1024,
    })
  } catch (error) {
    await writeFile(log, error.stderr ?? '')
    throw new Error(`Preview packaging failed (${error.code ?? error.signal ?? error.message}). See ${log}`)
  }
  await writeFile(log, result.stderr)
  const bundle = result.stdout.trim()
  if (!bundle.startsWith(join(source, 'apps/native/target') + '/') || !bundle.endsWith('.app')) {
    throw new Error(`Unexpected preview output: ${bundle}`)
  }
  const paths = run('/usr/bin/find', [bundle, '-type', 'f', '-print0']).split('\0')
    .filter(Boolean).map((path) => relative(bundle, path)).sort()
  const manifest = await inventory(bundle, paths)
  const binary = join(bundle, 'Contents/MacOS/halo-app')
  const bridge = join(bundle, 'Contents/MacOS/halo-bridge')
  const linked = Object.fromEntries([binary, bridge].map((path) => [
    relative(bundle, path),
    run('/usr/bin/xcrun', ['otool', '-L', path]).split('\n').slice(1).filter(Boolean).map((line) => line.trim()),
  ]))
  await writeJson(join(directory, `${name}-bundle.json`), {
    bundle: relative(directory, bundle),
    inventory: manifest,
    linked,
  })
  return { binary, bridge, manifest }
}
