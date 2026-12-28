//! Background `peerparty-vkframes` fence-wait worker for fallback GPU copies and CPU
//! pixel readback.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};

use peerparty_vk_proto::vk_ffi::raw::MappedMemoryRange;

use super::{Done, Job, capture};

pub(super) fn spawn_worker(
    dev: usize,
    wait: usize,
    invalidate: usize,
    stop: Arc<AtomicBool>,
) -> Option<(mpsc::Sender<Job>, std::thread::JoinHandle<()>)> {
    let (tx, rx) = mpsc::channel::<Job>();
    let spawned = std::thread::Builder::new()
        .name("peerparty-vkframes".into())
        .spawn(move || {
            // SAFETY: `wait` is `fx.wait_fences`, matching `vkWaitForFences`.
            let wait: unsafe extern "system" fn(usize, u32, *const u64, u32, u64) -> i32 =
                unsafe { std::mem::transmute(wait) };
            let invalidate: Option<
                unsafe extern "system" fn(usize, u32, *const MappedMemoryRange) -> i32,
            > = (invalidate != 0).then(|| {
                // SAFETY: `invalidate` is `vkInvalidateMappedMemoryRanges`.
                unsafe { std::mem::transmute(invalidate) }
            });
            let invalidate_if_non_coherent = |mem: u64, coherent: bool| {
                if !coherent && let Some(inv) = invalidate {
                    let range = MappedMemoryRange {
                        s_type: 6,
                        next: 0,
                        memory: mem,
                        offset: 0,
                        size: u64::MAX,
                    };
                    // SAFETY: `mem` is mapped readback memory on `dev`.
                    unsafe { inv(dev, 1, &range) };
                }
            };
            for job in rx {
                loop {
                    // SAFETY: `dev` and `job.fence` remain alive while jobs are processed.
                    let r = unsafe { wait(dev, 1, &job.fence, 1, 100_000_000) };
                    if r == 0 {
                        match &job.done {
                            Done::Publish {
                                generation, slot, ..
                            } => capture::publish(*generation, *slot, 0),
                            Done::DeliverFile {
                                bits,
                                stride,
                                mem,
                                coherent,
                                file,
                            } => {
                                invalidate_if_non_coherent(*mem, *coherent);
                                // SAFETY: Fence signalled; mapped buffer remains live until `end_thread`.
                                unsafe { file.deliver_slot(*bits as *const u8, *stride as usize) };
                            }
                            Done::Deliver {
                                bits,
                                kind,
                                stride,
                                mem,
                                coherent,
                                frames,
                            } => {
                                invalidate_if_non_coherent(*mem, *coherent);
                                let mut f = crate::sys::lock(frames);
                                // SAFETY: Fence signalled; mapped buffer remains live until `end_thread`.
                                unsafe { f.deliver(*kind, *bits as *const u8, *stride as usize) };
                            }
                        }
                        break;
                    }
                    // The device is lost, or going (`end_thread`): not waited on any more.
                    if r < 0 || stop.load(Ordering::Acquire) {
                        break;
                    }
                }
                if let Done::Publish {
                    generation,
                    slot,
                    in_flight,
                } = &job.done
                {
                    let _ = in_flight[*slot].compare_exchange(
                        *generation,
                        0,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    );
                }
                job.busy.store(false, Ordering::Release);
            }
        });
    let Ok(thread) = spawned else {
        return None;
    };
    Some((tx, thread))
}
