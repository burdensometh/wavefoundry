# WFV1 storage layout

Integers are little-endian. A short label starts with a byte length and uses ASCII letters, digits, hyphen, underscore, and period. CRCs are IEEE CRC-32 over byte sequences preceding the checksum in their section. CRCs support accidental loss and quality diagnosis.

## Header

The header starts with `WFV1`, a 32-bit total header length, and four 64-bit integers for capture start, exclusive end, nominal block duration, and clock frequency. A 16-bit lane count precedes the capture identity label and lane labels, in physical order. A 32-bit CRC closes the section. The maximum header size is 16 KiB, and the maximum lane count is 128.

Blocks follow the grid starting at the capture start. The last block ends at the declared capture end. A sealed archive has at most one million blocks. Ticks and positive frequencies fit in the range through signed 64-bit maximum.

## Block

A block starts with a frame mark, a 32-bit total frame size, a 32-bit zero-based block number, and two 64-bit endpoints. Two frame layouts are read. New archives write `WFB2`; `WFB1` frames from earlier writers remain readable.

The lane table holds three 32-bit fields per lane for valid payload bits, stored run count, and payload CRC. For a `WFB2` frame, per-lane checkpoint tables follow the fixed lane table, each preceded by a 32-bit entry count and holding 18-byte records (run index, bit offset, previous state, tick, reserved byte). Payloads follow, in lane order, each rounded up to a whole byte. A frame CRC closes the section. Blocks are limited to 32 MiB before parsing and allocation.

Payload bits occupy the low bit of each byte first. A fixed-width word is emitted highest bit first into that stream. The first state uses two bits: 0 for low, 1 for high, and 2 for masked. The first run and all subsequent runs encode a positive length as zero bits followed by its binary representation. The number of leading zeros equals the representation width minus one.

Subsequent states are stored with a single selector. After low, selector zero means high and one means masked. After high, zero means low and one means masked. After masked, zero means low and one means high. Adjacent stored runs in one lane cannot have the same state. Unused bits in the final byte must be zero. The declared runs must consume the bit window exactly and cover the block. Same-state endpoints across consecutive frames describe a continuous interval.

### Checkpoints

A `WFB2` lane records a checkpoint every 64 stored runs after the first. A checkpoint names the run index, its bit offset in the lane's window, its first tick, and the state of the preceding run. The first stored run is implicit at bit zero, the block start, and its state is read absolutely. The table is therefore empty for lanes with 64 or fewer stored runs.

A reader that wants one narrow window opens the checkpoint at or before the first intersecting run and decodes forward. It therefore touches at most 64 extra runs plus the runs that intersect the request, not the whole block. Work accounting charges only the bits and runs actually decoded. A `WFB1` lane has no stored table; the reader reconstructs the same checkpoints by scanning its payload once, so narrow reads still work but do not gain the bound.

The checkpoint table is redundant with the payload. `verify` decodes every run of every lane and also reconstructs the table to confirm it matches the stored one.

## Directory and trailer

The directory starts with `WFD1` and a 32-bit count. Each entry holds its 64-bit byte offset, 32-bit length, and 64-bit start and end ticks. Entries are contiguous in bytes and time. The directory ends with a CRC. The 16-byte trailer contains `WFE1`, the 64-bit absolute directory offset, and a CRC.

A live or interrupted recording can have a complete header and consecutive frames followed by an absent or incomplete directory. A scan confirms only contiguous, fully verified frames. A header's declared range is the intended extent. The confirmed prefix stops at the first unavailable or invalid frame.
