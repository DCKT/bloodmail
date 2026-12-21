fn main() {
    #[cfg(any(debug_assertions, feature = "tooling"))]
    if std::env::args().any(|a| a == "--webkit-selftest") {
        app::selftest::main();
        return;
    }
    app::boot::run();
}
