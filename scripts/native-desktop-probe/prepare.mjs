import { build, snapshot } from './build.mjs'
import { privateDirectory } from '../native-baseline/scratch.mjs'

const directory = await privateDirectory('native-desktop-probe-')
console.log(directory)
const { source } = await snapshot(directory)
const { binary } = await build(directory, source, 'candidate')
console.log(binary)
