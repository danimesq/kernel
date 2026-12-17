use core::alloc::{GlobalAlloc, Layout};

use crate::memory::Enomem;

// Necessary because GlobalAlloc::dealloc requires the layout to be the same, and therefore Box
// cannot be used for increased alignment directly.
pub struct AlignedBox<T: ?Sized, const ALIGN: usize> {
    inner: *mut T,
}
unsafe impl<T: Send + ?Sized, const ALIGN: usize> Send for AlignedBox<T, ALIGN> {}
unsafe impl<T: Sync + ?Sized, const ALIGN: usize> Sync for AlignedBox<T, ALIGN> {}

/// # Safety
/// All types implementing this trait must be valid when zeroed
pub unsafe trait ValidForZero {}
unsafe impl<const N: usize> ValidForZero for [u8; N] {}
unsafe impl ValidForZero for u8 {}

impl<T: ?Sized, const ALIGN: usize> AlignedBox<T, ALIGN> {
    fn layout(&self) -> Layout {
        layout_upgrade_align(Layout::for_value::<T>(self), ALIGN)
    }
}
const fn layout_upgrade_align(layout: Layout, align: usize) -> Layout {
    const fn max(a: usize, b: usize) -> usize {
        if a > b {
            a
        } else {
            b
        }
    }
    let Ok(x) = Layout::from_size_align(layout.size(), max(align, layout.align())) else {
        panic!("failed to calculate layout");
    };
    x
}

impl<T, const ALIGN: usize> AlignedBox<T, ALIGN> {
    #[inline(always)]
    pub fn try_zeroed() -> Result<Self, Enomem>
    where
        T: ValidForZero,
    {
        Ok(unsafe {
            let ptr =
                crate::ALLOCATOR.alloc_zeroed(layout_upgrade_align(Layout::new::<T>(), ALIGN));
            if ptr.is_null() {
                return Err(Enomem);
            }
            Self { inner: ptr.cast() }
        })
    }
}
impl<T, const ALIGN: usize> AlignedBox<[T], ALIGN> {
    #[cfg(not(test))]
    #[inline]
    pub fn try_zeroed_slice(len: usize) -> Result<Self, Enomem>
    where
        T: ValidForZero,
    {
        Ok(unsafe {
            let ptr = crate::ALLOCATOR.alloc_zeroed(layout_upgrade_align(
                Layout::array::<T>(len).unwrap(),
                ALIGN,
            ));
            if ptr.is_null() {
                return Err(Enomem);
            }
            Self {
                inner: core::ptr::slice_from_raw_parts_mut(ptr.cast(), len),
            }
        })
    }
    #[cfg(test)]
    pub fn try_zeroed_slice(len: usize) -> Result<Self, Enomem>
    where
        T: ValidForZero,
    {
        let mut values = Vec::with_capacity(len);
        for _ in 0..len {
            // SAFETY: ValidForZero guarantees that an all-zero bit pattern is
            // a valid value for T.
            values.push(unsafe { core::mem::zeroed() });
        }
        let boxed: &mut [T] = Box::leak(values.into_boxed_slice());
        Ok(Self {
            inner: core::ptr::slice_from_raw_parts_mut(core::ptr::from_mut(boxed).cast(), len),
        })
    }
}

impl<T: ?Sized, const ALIGN: usize> core::fmt::Debug for AlignedBox<T, ALIGN> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "[aligned box at {:p}, size {} alignment {}]",
            self.inner,
            self.layout().size(),
            self.layout().align()
        )
    }
}
#[cfg(not(test))]
impl<T: ?Sized, const ALIGN: usize> Drop for AlignedBox<T, ALIGN> {
    fn drop(&mut self) {
        unsafe {
            let layout = self.layout();
            core::ptr::drop_in_place(self.inner);
            crate::ALLOCATOR.dealloc(self.inner.cast(), layout);
        }
    }
}
impl<T: ?Sized, const ALIGN: usize> core::ops::Deref for AlignedBox<T, ALIGN> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        unsafe { &*self.inner }
    }
}
impl<T: ?Sized, const ALIGN: usize> core::ops::DerefMut for AlignedBox<T, ALIGN> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        unsafe { &mut *self.inner }
    }
}
impl<T: Clone + ValidForZero, const ALIGN: usize> Clone for AlignedBox<T, ALIGN> {
    fn clone(&self) -> Self {
        let mut new =
            Self::try_zeroed().unwrap_or_else(|_| alloc::alloc::handle_alloc_error(self.layout()));
        T::clone_from(&mut new, self);
        new
    }
}
impl<T: Clone + ValidForZero, const ALIGN: usize> Clone for AlignedBox<[T], ALIGN> {
    fn clone(&self) -> Self {
        let mut new = Self::try_zeroed_slice(self.len())
            .unwrap_or_else(|_| alloc::alloc::handle_alloc_error(self.layout()));
        for (i, val) in self.iter().enumerate() {
            if let Some(new_inner) = new.get_mut(i) {
                new_inner.clone_from(val);
            } else {
                unreachable!();
            }
        }
        new
    }
}

#[cfg(test)]
mod tests {
    use super::AlignedBox;

    #[test]
    fn zeroed_slice_has_requested_length_and_zeroed_elements() {
        let mut bytes = AlignedBox::<[u8], 64>::try_zeroed_slice(32)
            .expect("allocate zeroed test slice");

        assert_eq!(bytes.len(), 32);
        assert!(bytes.iter().all(|byte| *byte == 0));

        bytes[0] = 0xA5;
        assert_eq!(bytes[0], 0xA5);
    }

    #[test]
    fn zeroed_empty_slice_has_zero_length() {
        let bytes = AlignedBox::<[u8], 64>::try_zeroed_slice(0)
            .expect("allocate empty test slice");
        assert!(bytes.is_empty());
    }
}
