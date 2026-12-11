---
title: Hybrid logical clocks
description: How Ahenk orders changes from devices whose clocks don't agree.
section: Concepts
order: 5
changing: true
---

Phones and laptops keep slightly different time. If ordering used wall clocks alone, a phone running a few seconds fast would win every conflict. A hybrid logical clock (HLC) fixes that: it follows the wall clock, but never runs backwards, and it jumps forward when it sees a later time from another device.

## What a value holds

An HLC value is one 64-bit integer made of two parts:

- **physical time**, the wall clock when the event happened, and
- **a counter**, which separates events that share the same physical time.

Comparing two values as integers gives their order. Ahenk stores the integer in `OplogEntry::timestamp`.

<aside class="note" data-kind="fixing">
<p>In 0.1 the physical part is microseconds shifted left by 16 bits, which needs about 67 bits and does not fit. The top bits are lost, so values are wrong today and go negative around December 2027. The fix branch changes the packing so physical time fits with room to spare.</p>
<p>Use <code>HybridLogicalClock</code>'s methods and ordering instead of decoding the integer yourself. That way your code keeps working when the packing changes.</p>
</aside>

## The rules

<ol class="steps">
<li><span><strong>Local event.</strong> Take the larger of the wall clock and the last value. If physical time didn't move, add one to the counter; if it did, reset the counter to zero.</span></li>
<li><span><strong>Receiving a value.</strong> Take the largest of the wall clock, the local value and the remote value. Add one to the counter of whichever side it matched, so the new value is after both.</span></li>
<li><span><strong>Comparing.</strong> Higher value is later. If two entries carry the same value, compare their <code>device_id</code>s so every device picks the same winner.</span></li>
</ol>

## In code

```rust
use ahenk::HybridLogicalClock;

let mut clock = HybridLogicalClock::now();

// A local event
clock.increment(None);

// An entry arrived from another device
let remote = HybridLogicalClock::from_timestamp(entry.timestamp);
clock.increment(Some(remote));

// Ordering
let a = HybridLogicalClock::from_timestamp(x.timestamp);
let b = HybridLogicalClock::from_timestamp(y.timestamp);
if a > b { /* x is later */ }
```

| Method | Returns |
| --- | --- |
| `HybridLogicalClock::now()` | A value for the current wall clock, counter zero |
| `HybridLogicalClock::new(time, counter)` | A value from a `DateTime<Utc>` and a counter |
| `from_timestamp(i64)` / `to_timestamp()` | Conversion to and from the stored integer |
| `physical_time()` | The physical part |
| `counter()` | The counter part |
| `increment(Option<Self>)` | Advances the clock for a local event, or past a remote value |

`build_oplog_entry` calls `HybridLogicalClock::now()` for you. If you write many entries in a tight loop, keep one clock and call `increment(None)` for each, so their order is exact even within one microsecond.

## What the clock does not do

It does not make clocks agree; a device whose clock is hours off will still stamp its entries hours off. It only guarantees that causally related events are ordered and that the order is the same everywhere.
