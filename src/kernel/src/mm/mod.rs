//! Memory management: physical page allocator, kernel heap and DMA buffers.

#[cfg_attr(not(feature = "selftest"), allow(dead_code))]
pub mod address_space;
pub mod dma;
pub mod heap;
pub mod mem;
