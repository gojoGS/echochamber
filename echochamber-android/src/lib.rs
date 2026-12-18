//! Native Android entry point for EchoChamber.

#![forbid(unsafe_code)]

pub fn start() {
    echochamber_app::run_mobile();
}

rune::android_main!(start);
