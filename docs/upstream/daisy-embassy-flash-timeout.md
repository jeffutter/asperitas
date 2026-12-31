# daisy-embassy: async flash calls panic when the chip is slow

Status: not posted. Upstream is <https://github.com/daisy-embassy/daisy-embassy>; master `537f521`
still panics. This repository uses upstream unchanged, so a slow chip still panics `main` and `rig`.

The text below is ready to use as an issue or pull request.

## Title

Return the status-poll timeout from `Flash::write_async` / `erase_async` instead of panicking

## Body

`Flash<Async>::wait_for_write_async` bounds the status auto-poll with a timeout (600 ms per sector
erase, 1.6 ms per page program) and then calls `.expect("Flash Timed out waiting for status match")`
on the result. A chip that misses the bound panics the whole firmware, and the caller has no way to
handle it. In an instrument that saves settings from its control task, that freezes the controls.

Proposed change:

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlashTimeout;

pub async fn write_async(&mut self, address: u32, data: &[u8]) -> Result<(), FlashTimeout>;
pub async fn erase_async(&mut self, address: u32, length: u32) -> Result<(), FlashTimeout>;
```

Both return at the first timeout, so nothing is programmed over a sector whose erase did not finish.
Dropping the auto-poll future aborts the poll in embassy-stm32 0.6.0, so the peripheral is usable
afterwards. This breaks the signatures of both functions; callers that want the old behaviour add
`.expect(..)`.

The timeout path has not been observed or forced on hardware.
