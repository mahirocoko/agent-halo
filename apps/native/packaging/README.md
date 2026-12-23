# Agent Halo Native Preview

Run these commands from the repository root on macOS with Rust, Cargo and the
Xcode command-line tools installed.

```sh
bundle="$(apps/native/packaging/preview.sh build)"
apps/native/packaging/preview.sh validate "$bundle"
apps/native/packaging/preview.sh install "$bundle"
```

The build command compiles locked releases of `halo-app` and `halo-bridge`
for the Rust host architecture and prints the path to its signed bundle under
`apps/native/target/native-preview.*/`. The plist uses the Cargo package
version of `halo-app`. Both binaries live in `Contents/MacOS` so the app can
resolve its bridge executable by sibling filename. The helper gets its own
ad hoc signature before the app bundle is signed, and validation checks both
signatures.

Preview builds default to keeping release build dependencies unstripped.
Older Rust toolchains can produce stripped proc-macro libraries that the
macOS 27 loader rejects. This setting applies to tools used during the
build and leaves the shipped executables' release profile in place.

Both architectures default to macOS 12.0 to cover Vision body-pose detection
and AppKit's notch safe-area APIs. You can set `MACOSX_DEPLOYMENT_TARGET` to a
newer version. Validation requires both executables to have the same
architecture and linked minimum macOS version as each other, and the plist
minimum must match the executables. Runtime compatibility at that minimum is
a separate check. The bundled Agent Halo icon is a local copy of the existing
project icon.

The install command copies a validated build to
`apps/native/target/native-preview-test-install/Agent Halo Native Preview.app`
and verifies the copy. It requires a fresh install directory and stops if that
directory already exists. To try a later build, move the previous test install
directory aside first. Each build gets a new directory. A failed build or
install can leave its directory behind for inspection.

The preview has bundle identifier `com.mahirocoko.agent-halo-native-preview`.
Packaging uses Cargo and macOS command-line tools. Both build and install leave
the app unopened. Test installation stays under the checkout. Runtime
verification, camera permission behavior, and release signing are separate
cutover checks.
