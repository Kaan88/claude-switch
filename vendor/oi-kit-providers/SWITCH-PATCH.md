This is the Apache-2.0 source of `oi-kit-providers 0.1.0-alpha.16` from crates.io, without its
`Cargo.lock`. See LICENSE.

`http_status.rs`: an error answer with `x-should-retry: false` is told to the retry loop of
`oi-kit-provider-types` (`retry::refused_for_good`). Upstream drops the headers of an error, so it
sends a request that can never succeed three more times. Replace this patch when oi-kit follows the
header itself.
