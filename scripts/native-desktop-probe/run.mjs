import { readFile, realpath } from 'node:fs/promises'
import { basename, dirname, join } from 'node:path'

import { reports, repository, run } from '../native-baseline/scratch.mjs'
import { build, inventory, writeJson } from './build.mjs'
import { instrument } from './instrument.mjs'
import { measure } from './measure.mjs'

const [argument, ...extra] = process.argv.slice(2)
if (process.platform !== 'darwin' || !argument || extra.length) {
  throw new Error('Use run.mjs <private probe directory from prepare.mjs> on macOS')
}
const directory = await realpath(argument)
if (dirname(directory) !== await realpath(reports) || !/^native-desktop-probe-[a-zA-Z0-9]+$/.test(basename(directory))) {
  throw new Error('Expected a dedicated ignored probe directory made by prepare.mjs')
}
const original = JSON.parse(await readFile(join(directory, 'candidate.json'), 'utf8'))
await readFile(join(directory, 'candidate-bundle.json'))
const paths = original.inventory.files.map(({ path }) => path)
const source = join(directory, 'source')
if ((await inventory(source, paths)).sha256 !== original.inventory.sha256) {
  throw new Error('Scratch candidate no longer matches its source inventory')
}
const wrapper = await instrument(directory, source)
const derived = await inventory(source, [...paths, wrapper].sort())
await writeJson(join(directory, 'instrumented-source.json'), {
  candidateSourceSha256: original.inventory.sha256,
  inventory: derived,
  harness: await inventory(repository, [
    'scripts/native-baseline/desktop-evidence.mjs',
    'scripts/native-baseline/measure.mjs',
    'scripts/native-baseline/scratch.mjs',
    'scripts/native-desktop-probe/build.mjs',
    'scripts/native-desktop-probe/desktop-measurement.rs',
    'scripts/native-desktop-probe/instrument.mjs',
    'scripts/native-desktop-probe/measure.mjs',
    'scripts/native-desktop-probe/owned-bridge.mjs',
    'scripts/native-desktop-probe/prepare.mjs',
    'scripts/native-desktop-probe/run.mjs',
  ]),
  startedAt: new Date().toISOString(),
  platform: {
    architecture: process.arch,
    model: run('/usr/sbin/sysctl', ['-n', 'hw.model']).trim(),
    macOS: run('/usr/bin/sw_vers', ['-productVersion']).trim(),
    macOSBuild: run('/usr/bin/sw_vers', ['-buildVersion']).trim(),
    rust: run('rustc', ['-Vv']).trim(),
    node: process.version,
  },
})
const bundle = await build(directory, source, 'instrumented')
console.log(bundle.binary)
await measure(directory, bundle, derived.sha256)
console.log(directory)
