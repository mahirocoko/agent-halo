import assert from 'node:assert/strict'
import { execFile } from 'node:child_process'
import { mkdir, readdir, readFile, writeFile } from 'node:fs/promises'
import { dirname, join } from 'node:path'
import { test } from 'node:test'
import { promisify } from 'node:util'
import { privateDirectory } from '../native-baseline/scratch.mjs'
import { instrument } from './instrument.mjs'

const execute = promisify(execFile)
const productPath = 'apps/native/crates/halo-app/src/product.rs'
const cameraPath = 'apps/native/crates/halo-companion/src/camera.rs'
const guardedDrain = `        if self.settings_receipt.borrow().is_none()
            && let Some(snapshot) = self.runtime.borrow().drain()
        {`
const applySnapshot = `
            self.update_snapshot(&snapshot);
            self.settings_trust
                .set(self.settings_trust.get().projection_consumed());
            self.newest.replace(Some(snapshot));`
const sourceFiles = {
  [productPath]: `        let companion =
            CompanionCoordinator::new(mtm, &config.directory).map_err(|error| error.to_string());
${guardedDrain}${applySnapshot}
            self.sync_power();
        }
        self.project_focus();
    }
`,
  'apps/native/crates/halo-app/src/integrated_smoke.rs': 'const SESSION: &str = "";\n    let port = product\n',
  'apps/native/crates/halo-companion/src/coordinator.rs': '    pub(crate) fn with_backends(',
  [cameraPath]: 'pub(crate) struct NativeCamera {',
}

async function scratchSource(files) {
  const directory = await privateDirectory('native-desktop-probe-test-')
  const source = join(directory, 'source')
  for (const [path, content] of Object.entries(files)) {
    const file = join(source, path)
    await mkdir(dirname(file), { recursive: true })
    await writeFile(file, content)
  }
  return { directory, source }
}

test('instrumentation keeps the guarded drain and marks only an applied snapshot', async () => {
  const { directory, source } = await scratchSource(sourceFiles)
  await instrument(directory, source)
  const content = await readFile(join(source, productPath), 'utf8')
  assert.ok(content.includes(`let mut updated = false;\n${guardedDrain}${applySnapshot}\n            updated = true;`))
  assert.ok(content.includes('self.project_focus();\n        if updated && self.config.fixture.is_some() {'))
  assert.ok(content.includes('measurement::observed(&shell, snapshot);'))
})

test('instrumentation rejects a changed snapshot guard before writing any changes', async () => {
  const files = {
    ...sourceFiles,
    [productPath]: sourceFiles[productPath].replace('settings_receipt.borrow().is_none()', 'settings_ready()'),
  }
  const { directory, source } = await scratchSource(files)
  await assert.rejects(instrument(directory, source), /Candidate anchor changed in .*product\.rs/)
  assert.deepEqual(await readdir(directory), ['source'])
  for (const [path, original] of Object.entries(files)) {
    assert.equal(await readFile(join(source, path), 'utf8'), original)
  }
})

test('instrumentation rejects a missing settings trust transition before writing any changes', async () => {
  const files = {
    ...sourceFiles,
    [productPath]: sourceFiles[productPath].replace(
      '            self.settings_trust\n                .set(self.settings_trust.get().projection_consumed());\n', '',
    ),
  }
  const { directory, source } = await scratchSource(files)
  await assert.rejects(instrument(directory, source), /Candidate anchor changed in .*product\.rs/)
  assert.deepEqual(await readdir(directory), ['source'])
  for (const [path, original] of Object.entries(files)) {
    assert.equal(await readFile(join(source, path), 'utf8'), original)
  }
})

test('instrumentation rejects a duplicate final anchor before writing any changes', async () => {
  const files = { ...sourceFiles, [cameraPath]: `${sourceFiles[cameraPath]}\n${sourceFiles[cameraPath]}` }
  const { directory, source } = await scratchSource(files)
  await assert.rejects(instrument(directory, source), /Candidate anchor changed in .*camera\.rs/)
  assert.deepEqual(await readdir(directory), ['source'])
  for (const [path, original] of Object.entries(files)) {
    assert.equal(await readFile(join(source, path), 'utf8'), original)
  }
})

const runMeasurement = `
  import { writeFile } from 'node:fs/promises'
  import { join } from 'node:path'
  const [moduleUrl, directory, binary] = process.argv.slice(1)
  const { measure } = await import(moduleUrl)
  await measure(directory, { binary, bridge: join(directory, 'stub-bridge') }, 'unused', async () => {
    await writeFile(join(directory, 'measurements.txt'), 'completed')
  })
`

for (const { name, script, passes } of [
  { name: 'a failed sweep', script: "printf 'PASS integrated native AppKit smoke\\n'\nexit 1", passes: false },
  { name: 'a zero-exit sweep missing its PASS marker', script: 'exit 0', passes: false },
  { name: 'a clean sweep with its PASS marker', script: "printf 'PASS integrated native AppKit smoke\\n'", passes: true },
]) {
  test(`${name} reports the correct exit status after collecting measurements`, { skip: process.platform !== 'darwin' }, async () => {
    const directory = await privateDirectory('native-desktop-probe-test-')
    const binary = join(directory, 'stub-app')
    await writeFile(binary, `#!/bin/sh\n${script}\n`, { mode: 0o700 })
    const invocation = execute(process.execPath, [
      '--input-type=module', '-e', runMeasurement, new URL('./measure.mjs', import.meta.url).href, directory, binary,
    ])
    if (passes) {
      await invocation
    } else {
      await assert.rejects(invocation, (error) =>
        error.code === 1 && error.stderr.includes('Integrated AppKit smoke sweep failed'))
    }
    const sweep = JSON.parse(await readFile(join(directory, 'sweep-processes.json'), 'utf8'))
    assert.equal(sweep.passed, passes)
    assert.equal(sweep.error === null, passes)
    assert.equal(await readFile(join(directory, 'measurements.txt'), 'utf8'), 'completed')
  })
}
