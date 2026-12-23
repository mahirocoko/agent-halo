import { constants } from 'node:fs'
import { copyFile, mkdir, readFile, writeFile } from 'node:fs/promises'
import { join } from 'node:path'

const app = 'apps/native/crates/halo-app/src'
const companion = 'apps/native/crates/halo-companion/src'
const applySnapshot = `        if self.settings_receipt.borrow().is_none()
            && let Some(snapshot) = self.runtime.borrow().drain()
        {
            self.update_snapshot(&snapshot);
            self.settings_trust
                .set(self.settings_trust.get().projection_consumed());
            self.newest.replace(Some(snapshot));`

export async function instrument(directory, source) {
  const staged = []
  async function edit(path, changes) {
    const original = await readFile(join(source, path), 'utf8')
    let content = original
    for (const [anchor, replacement] of changes) {
      if (content.split(anchor).length !== 2) throw new Error(`Candidate anchor changed in ${path}`)
      content = content.replace(anchor, replacement)
    }
    staged.push({ path, original, content })
  }

  const wrapper = `${app}/desktop_measurement.rs`
  await edit(`${app}/integrated_smoke.rs`, [
    ['const SESSION:', '#[path = "desktop_measurement.rs"]\npub(crate) mod measurement;\n\nconst SESSION:'],
    ['    let port = product', `    assert!(options.capture_directory.is_none(), "Desktop probe forbids captures");
    if let Ok(mode) = std::env::var("HALO_DESKTOP_PROBE") {
        measurement::start(mtm, shell.clone(), product, outcome, mode);
        return;
    }
    let port = product`],
  ])

  await edit(`${app}/product.rs`, [
    [`let companion =
            CompanionCoordinator::new(mtm, &config.directory).map_err(|error| error.to_string());`, `let companion = if fixture {
            CompanionCoordinator::new_probe_fixture(mtm, &config.directory)
        } else {
            CompanionCoordinator::new(mtm, &config.directory)
        }.map_err(|error| error.to_string());`],
    [applySnapshot, `        let mut updated = false;\n${applySnapshot}\n            updated = true;`],
    [`        self.project_focus();
    }`, `        self.project_focus();
        if updated && self.config.fixture.is_some() {
            if let (Some(shell), Some(snapshot)) = (self.shell.upgrade(), self.newest.borrow().as_deref()) {
                crate::integrated_smoke::measurement::observed(&shell, snapshot);
            }
        }
    }`],
  ])

  await edit(`${companion}/coordinator.rs`, [
    ['    pub(crate) fn with_backends(', `    /// Scratch smoke fixture with no system camera or notification owner.
    pub fn new_probe_fixture(
        mtm: MainThreadMarker,
        storage_dir: impl AsRef<Path>,
    ) -> Result<Self, CompanionError> {
        Self::with_backends(
            mtm,
            storage_dir.as_ref(),
            Box::new(crate::camera::ProbeCamera),
            Arc::new(|_| NotificationOutcome::Skipped),
            now_ms()?,
        )
    }

    pub(crate) fn with_backends(`],
  ])

  await edit(`${companion}/camera.rs`, [
    ['pub(crate) struct NativeCamera {', `pub(crate) struct ProbeCamera;

impl Camera for ProbeCamera {
    fn start(&mut self, _: Exercise) {
        panic!("Desktop probe must not start Movement");
    }
    fn poll(&mut self) {}
    fn frame(&self) -> Option<CameraFrame> { None }
    fn take_completed(&mut self) -> bool { false }
    fn preview_layer(&self) -> Option<&CALayer> { None }
    fn preview_rect(&self) -> Option<NSRect> { None }
    fn stop(&mut self) {}
    fn released(&self) -> bool { true }
}

pub(crate) struct NativeCamera {`],
  ])

  const originals = join(directory, 'originals')
  await mkdir(originals)
  await copyFile(new URL('./desktop-measurement.rs', import.meta.url), join(source, wrapper), constants.COPYFILE_EXCL)
  for (const { path, original, content } of staged) {
    await writeFile(join(originals, path.split('/').at(-1)), original, { flag: 'wx' })
    await writeFile(join(source, path), content)
  }
  return wrapper
}
