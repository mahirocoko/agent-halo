// Compiled only into the scratch copy of the integrated smoke driver.
use std::cell::{OnceCell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use halo_runtime::RuntimeSnapshot;
use halo_ui::{Action, Surface};
use objc2::MainThreadMarker;
use objc2_app_kit::NSAccessibility;

use crate::product::Product;
use crate::shell::{Shell, timer};

const WARMUP_SECONDS: f64 = 5.0;
const HOLD_SECONDS: f64 = 66.0;
const LAST_EVENT: &str = "fixture-latency-100";
const IDLE_EVENT: &str = "fixture-idle-seed";

thread_local! {
    static OBSERVED: RefCell<Option<String>> = const { RefCell::new(None) };
}

struct Fixture {
    mtm: MainThreadMarker,
    shell: Rc<Shell>,
    product: Rc<Product>,
    outcome: Rc<OnceCell<Result<(), String>>>,
}

impl Fixture {
    fn finish(&self, result: Result<(), String>) {
        self.outcome.set(result).ok();
        crate::stop_product(self.mtm, &self.product);
    }

    fn check(&self, route: Option<Surface>) -> Result<(), String> {
        if !self.shell.notch.isVisible()
            || self.shell.notch.isKeyWindow()
            || self.shell.expanded.get() != route.is_some()
            || self.shell.view.mounted_surface() != route
        {
            return Err(format!(
                "AppKit window did not hold passive route {route:?}"
            ));
        }
        Ok(())
    }

    fn after(self: &Rc<Self>, seconds: f64, action: impl Fn(&Rc<Self>) + 'static) {
        let fixture = self.clone();
        timer(seconds, false, move |_| action(&fixture));
    }

    fn poll(
        self: &Rc<Self>,
        limit: Duration,
        predicate: impl Fn(&Self) -> bool + 'static,
        next: impl Fn(&Rc<Self>) + 'static,
    ) {
        let fixture = self.clone();
        let start = Instant::now();
        timer(0.1, true, move |timer| {
            if predicate(&fixture) {
                timer.invalidate();
                next(&fixture);
            } else if start.elapsed() > limit {
                timer.invalidate();
                fixture.finish(Err("Probe timed out waiting for fixture projection".into()));
            }
        });
    }

    fn idle(
        self: &Rc<Self>,
        name: &'static str,
        route: Option<Surface>,
        next: impl Fn(&Rc<Self>) + 'static,
    ) {
        let verify = move |fixture: &Fixture| {
            fixture.check(route)?;
            if fixture.product.snapshot().is_none_or(|snapshot| {
                snapshot.notch.replay_id.as_deref() != Some(IDLE_EVENT)
                    || format!("{:?}", snapshot.notch.status) != "Working"
            }) {
                return Err("Synthetic idle projection changed".into());
            }
            Ok(())
        };
        if let Err(error) = verify(self) {
            self.finish(Err(error));
            return;
        }
        println!("probe idle {name} start");
        self.after(HOLD_SECONDS, move |fixture| {
            if let Err(error) = verify(fixture) {
                fixture.finish(Err(error));
                return;
            }
            println!("probe idle {name} end");
            next(fixture);
        });
    }

    fn events(self: &Rc<Self>) {
        if let Err(error) = self.check(None) {
            self.finish(Err(error));
            return;
        }
        let port = self.product.fixture_port().expect("fixture bridge");
        println!("probe events {port}");
        self.poll(
            Duration::from_secs(90),
            |_| OBSERVED.with(|last| last.borrow().as_deref() == Some(LAST_EVENT)),
            |fixture| fixture.finish(Ok(())),
        );
    }
}

pub(super) fn start(
    mtm: MainThreadMarker,
    shell: Rc<Shell>,
    product: Rc<Product>,
    outcome: Rc<OnceCell<Result<(), String>>>,
    mode: String,
) {
    let fixture = Rc::new(Fixture {
        mtm,
        shell,
        product,
        outcome,
    });
    fixture.after(0.001, move |fixture| {
        if let Err(error) = fixture.check(None) {
            fixture.finish(Err(error));
            return;
        }
        println!("probe ready");
        match mode.as_str() {
            "startup" => fixture.finish(Ok(())),
            "full" => {
                let port = fixture.product.fixture_port().expect("fixture bridge");
                println!("probe seed {port}");
                fixture.poll(
                    Duration::from_secs(10),
                    |fixture| {
                        fixture.product.snapshot().is_some_and(|snapshot| {
                            snapshot.notch.replay_id.as_deref() == Some(IDLE_EVENT)
                        })
                    },
                    |fixture| {
                        fixture.after(WARMUP_SECONDS, |fixture| {
                            fixture.idle("collapsed", None, |fixture| {
                                fixture.shell.handle(Action::Select(Surface::Sessions));
                                fixture.after(WARMUP_SECONDS, |fixture| {
                                    fixture.idle("panel", Some(Surface::Sessions), |fixture| {
                                        fixture.shell.handle(Action::Close);
                                        fixture.after(1.0, |fixture| fixture.events());
                                    });
                                });
                            });
                        })
                    },
                );
            }
            _ => fixture.finish(Err("Unknown desktop probe mode".into())),
        }
    });
}

pub(crate) fn observed(shell: &Shell, snapshot: &RuntimeSnapshot) {
    let Some(id) = snapshot
        .notch
        .replay_id
        .as_deref()
        .filter(|id| id.starts_with("fixture-latency-"))
    else {
        return;
    };
    if shell.expanded.get() || !shell.notch.isVisible() {
        return;
    }
    let status = format!("{:?}", snapshot.notch.status);
    let expected = match status.as_str() {
        "Attention" => "Open Agent Halo. Question ",
        "Working" => "Open Agent Halo. Working ",
        _ => return,
    };
    OBSERVED.with(|last| {
        if last.borrow().as_deref() != Some(id)
            && super::find_button(shell.view.view(), |button| {
                button
                    .accessibilityLabel()
                    .is_some_and(|label| label.to_string().starts_with(expected))
            })
            .is_some()
        {
            last.replace(Some(id.to_owned()));
            println!("probe applied {id} {status}");
        }
    });
}
