//! The web UI's entry point, run by its generated JavaScript when the page loads.

#[cfg(target_arch = "wasm32")]
fn main() {
    fools_bar_web::start();
}

// The UI only runs in the browser; natively the crate is built for its tests.
#[cfg(not(target_arch = "wasm32"))]
fn main() {}
