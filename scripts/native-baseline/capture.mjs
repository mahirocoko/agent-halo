import { constants } from 'node:fs'
import { copyFile, cp, lstat, mkdir, readFile, readdir, readlink, rm, writeFile } from 'node:fs/promises'
import { createServer } from 'node:net'
import { basename, dirname, isAbsolute, join, relative, resolve } from 'node:path'
import { chromium } from '@playwright/test'
import { archiveLegacy, baseline, candidateFiles, privateDirectory, repository, run, sha256 } from './scratch.mjs'

const candidate = await candidateFiles()
const candidateSha256 = sha256(JSON.stringify(candidate))
const directory = await privateDirectory('native-baseline-capture-')
const { source, tree, archiveSha256 } = await archiveLegacy(directory)
try {
  for (const { file } of candidate.filter(({ file }) => file.startsWith('tests/native-baseline/'))) {
    const target = join(source, file)
    await mkdir(dirname(target), { recursive: true })
    await copyFile(join(repository, file), target)
  }
  const lock = await readFile(join(source, 'pnpm-lock.yaml'))
  const installedLock = await readFile(join(repository, 'node_modules/.pnpm/lock.yaml'))
  if (!lock.equals(installedLock)) throw new Error('Installed pnpm dependencies do not match the archived lockfile')
  for (const path of ['node_modules', 'apps/desktop/node_modules']) {
    await cp(join(repository, path), join(source, path), {
      recursive: true,
      verbatimSymlinks: true,
      mode: constants.COPYFILE_FICLONE,
      filter: async (from, to) => {
        if (['.bin', '.cache', '.modules.yaml', '.vite', '.vite-temp'].includes(basename(from))) return false
        if ((await lstat(from)).isSymbolicLink()) {
          const target = await readlink(from)
          if (isAbsolute(target) || relative(source, resolve(dirname(to), target)).split('/')[0] === '..') {
            throw new Error('Installed dependency symlink escapes the archived workspace')
          }
        }
        return true
      },
    })
  }
  const chromiumVersion = await (async () => {
    const browser = await chromium.launch({ channel: 'chrome' })
    try {
      return browser.version()
    } finally {
      await browser.close()
    }
  })()
  const probe = createServer()
  await new Promise((listening, reject) => {
    probe.once('error', reject)
    probe.listen(0, '127.0.0.1', listening)
  })
  const { port } = probe.address()
  await new Promise((closed) => probe.close(closed))
  run(
    process.execPath,
    ['node_modules/@playwright/test/cli.js', 'test', '--config', 'tests/native-baseline/playwright.config.ts'],
    {
      cwd: source,
      stdio: 'inherit',
      env: {
        ...process.env,
        NATIVE_BASELINE_SCREEN_DIR: directory,
        NATIVE_BASELINE_PORT: String(port),
        NATIVE_BASELINE_UPDATE: '0',
      },
    },
  )

  if (sha256(JSON.stringify(await candidateFiles())) !== candidateSha256) {
    throw new Error('Native baseline inputs changed during capture')
  }
  const names = (await readdir(directory)).filter((file) => file.endsWith('.png')).sort()
  if (names.length !== 28) throw new Error(`Expected 28 screenshots, received ${names.length}`)
  const screens = await Promise.all(
    names.map(async (name) => {
      const image = await readFile(join(directory, name))
      return { image: name, sha256: sha256(image), width: image.readUInt32BE(16), height: image.readUInt32BE(20) }
    }),
  )
  const fixtures = await Promise.all(
    ['replay-input.json', 'projection-expected.json', 'reconnect-expected.json'].map(async (name) => ({
      file: name,
      sha256: sha256(await readFile(join(source, 'tests/native-baseline', name))),
    })),
  )
  await writeFile(
    join(directory, 'manifest.json'),
    `${JSON.stringify(
      {
        baseline,
        tree,
        archiveSha256,
        candidateSha256,
        candidate,
        browser: chromiumVersion,
        node: process.version,
        pnpm: run('pnpm', ['--version']).trim(),
        platform: process.platform,
        architecture: process.arch,
        locale: 'en-US',
        timezone: 'UTC',
        screens,
        fixtures,
      },
      null,
      2,
    )}\n`,
  )
  console.log(
    `Captured ${names.length} synthetic screens in tests/native-baseline/test-results/${basename(directory)}/`,
  )
} finally {
  await rm(source, { recursive: true, force: true })
}
