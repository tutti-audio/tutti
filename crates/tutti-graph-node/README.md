# tutti-graph-node

What you write against to make an audio processor for tutti: the `Node` trait with its ports, latency and tail, the events and params it reads and writes, and the transport time it sees.

Use it to write a node (a filter, an instrument, a plugin host) that runs inside the tutti graph, or to drive one by hand in a test. The graph that compiles, edits and renders nodes is [`tutti-graph`](https://crates.io/crates/tutti-graph). Most people will reach both through the `tutti` crate.

This crate is part of [tutti](https://github.com/tutti-audio/tutti), a real-time audio engine for Rust.

## License

Licensed under either of [Apache License, Version 2.0](https://github.com/tutti-audio/tutti/blob/main/LICENSE-APACHE) or [MIT license](https://github.com/tutti-audio/tutti/blob/main/LICENSE-MIT) at your option.

### Contribution

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in tutti by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.
