# External images on thread open

The app's HTML worker preserves sanitized absolute HTTP and HTTPS image sources as inert URLs. When WebKit shows the thread, the app's content-world helper activates those URLs. The same helper activates sources in messages appended or replaced while the slot is visible. Offline runs use the original document policy and rule list.

The online WebKit rule list permits HTTP and HTTPS image requests. The sanitizer still scrubs CSS fetches, and the document CSP still restricts other resource types. Image requests use a no-referrer policy. Embedded CID images follow the existing path.

The HTML regression check covers both whole documents and message fragments. The windowless WebKit self-test confirms zero requests during prefetch and two image requests when opening the thread and appending a message. The WebKit test used a loopback listener with approval. All mailbox data came from fixtures.

`cargo fmt --all --check`, `cargo clippy --locked --offline --workspace --all-targets -- -D warnings`, and `cargo test --locked --offline -p html` passed. The first app test run hit a timing failure in the fake account lifecycle script. The script passed on retry. The mail-core loopback suite remains a reviewer check.
