//! Small inline stack buffer falling back to heap `Vec` only above `N` entries.

use peerparty_vk_proto::swapchain_lifecycle::PresentBatchItem;

use crate::vk;

pub(super) const INLINE_CAP: usize = 8;

pub(super) enum InlineBatch<T, const N: usize> {
    Inline { buf: [T; N], len: usize },
    Heap(Vec<T>),
}

impl<T: Copy, const N: usize> InlineBatch<T, N> {
    pub(super) fn new(default: T) -> Self {
        Self::Inline {
            buf: [default; N],
            len: 0,
        }
    }

    pub(super) fn push(&mut self, value: T, overflow_cap: usize) {
        match self {
            Self::Inline { buf, len } => {
                if let Some(slot) = buf.get_mut(*len) {
                    *slot = value;
                    *len += 1;
                } else {
                    let mut heap = Vec::with_capacity(overflow_cap.max(N.saturating_add(1)));
                    heap.extend_from_slice(buf);
                    heap.push(value);
                    *self = Self::Heap(heap);
                }
            }
            Self::Heap(heap) => heap.push(value),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        match self {
            Self::Inline { len, .. } => *len == 0,
            Self::Heap(heap) => heap.is_empty(),
        }
    }

    pub(super) fn as_slice(&self) -> &[T] {
        match self {
            Self::Inline { buf, len } => buf.get(..*len).unwrap_or_default(),
            Self::Heap(heap) => heap.as_slice(),
        }
    }
}

pub(super) fn item(
    batch_index: usize,
    swapchain: vk::VkSwapchainKHR,
    image_index: usize,
) -> PresentBatchItem {
    PresentBatchItem {
        batch_index,
        swapchain,
        image_index,
    }
}

pub(super) fn virtual_batch() -> InlineBatch<PresentBatchItem, INLINE_CAP> {
    InlineBatch::new(item(0, 0, 0))
}

pub(super) fn real_batch() -> InlineBatch<usize, INLINE_CAP> {
    InlineBatch::new(0)
}
