//! Standalone probe for the upstream hypnus 0.2.0 spike.
//!
//! Usage: `hypnus-spike <timer|wait|foliage> [thread]`
//! - buffer is a 4KB page-aligned allocation; a normal `Vec<u8>` buffer
//!   crashed in the probe and is intentionally not used here
//! - default caller is the main thread; `thread` runs on a spawned std thread

#![allow(unsafe_code)]

use core::ffi::c_void;
use std::alloc::{Layout, alloc_zeroed, dealloc};

const PAGE: usize = 0x1000;

fn fill(buffer: &mut [u8]) {
    for (index, byte) in buffer.iter_mut().enumerate() {
        *byte = (index as u8).wrapping_mul(37).wrapping_add(11);
    }
}

fn run(strategy: &str) -> bool {
    let layout = Layout::from_size_align(PAGE, PAGE).expect("page layout");
    let ptr = unsafe { alloc_zeroed(layout) };
    if ptr.is_null() {
        eprintln!("allocation failed");
        return false;
    }
    let buffer = unsafe { std::slice::from_raw_parts_mut(ptr, PAGE) };
    fill(buffer);
    let original = buffer.to_vec();
    let base = ptr.cast::<c_void>();
    let len = PAGE as u64;
    println!("strategy={strategy} page_aligned=true base={base:p} len={len}");
    match strategy {
        "timer" => hypnus::timer!(base, len, 1u64),
        "wait" => hypnus::wait!(base, len, 1u64),
        "foliage" => hypnus::foliage!(base, len, 1u64),
        _ => {
            eprintln!("unknown strategy: {strategy}");
            unsafe { dealloc(ptr, layout) };
            return false;
        }
    }
    let restored = buffer == original.as_slice();
    println!("restored={restored}");
    unsafe { dealloc(ptr, layout) };
    restored
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let strategy = args.get(1).cloned().unwrap_or_else(|| "timer".to_string());
    let use_thread = args.iter().skip(2).any(|arg| arg == "thread");
    println!("caller_thread={use_thread}");
    let ok = if use_thread {
        let strategy_for_thread = strategy.clone();
        std::thread::spawn(move || run(&strategy_for_thread)).join().unwrap_or(false)
    } else {
        run(&strategy)
    };
    if !ok {
        std::process::exit(1);
    }
}
