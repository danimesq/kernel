use core::marker::PhantomData;

use crate::{Arch, PageFlags, PhysicalAddress};

#[derive(Clone, Copy, Debug)]
pub struct PageEntry<A> {
    data: u64,
    phantom: PhantomData<A>,
}

impl<A: Arch> PageEntry<A> {
    /// Construct a descriptor using the original pointer-sized API.
    #[inline(always)]
    pub fn new(address: usize, flags: usize) -> Self {
        Self::new_u64(address as u64, flags as u64)
    }

    /// Construct a descriptor without truncating an LPAE address or flags.
    #[inline(always)]
    pub fn new_u64(address: u64, flags: u64) -> Self {
        Self::try_new_u64(address, flags).expect("invalid page-table descriptor")
    }

    /// Try to construct a descriptor using the original pointer-sized API.
    #[inline(always)]
    pub fn try_new(address: usize, flags: usize) -> Option<Self> {
        Self::try_new_u64(address as u64, flags as u64)
    }

    /// Build a descriptor without truncating a physical address or flags.
    #[inline(always)]
    pub fn try_new_u64(address: u64, flags: u64) -> Option<Self> {
        if address & (A::PAGE_OFFSET_MASK as u64) != 0 {
            return None;
        }

        let page_number = address >> A::PAGE_SHIFT;
        if page_number & !A::ENTRY_ADDRESS_MASK_U64 != 0 {
            return None;
        }

        let address_bits = A::ENTRY_ADDRESS_MASK_U64 << A::ENTRY_ADDRESS_SHIFT;
        if flags & address_bits != 0 {
            return None;
        }

        Some(unsafe {
            Self::from_data_u64((page_number << A::ENTRY_ADDRESS_SHIFT) | flags)
        })
    }

    /// Construct a descriptor from the original pointer-sized representation.
    ///
    /// Use `from_data_u64` for descriptors containing bits above the native
    /// pointer width, as is required by ARMv7 LPAE.
    #[inline(always)]
    pub unsafe fn from_data(data: usize) -> Self {
        unsafe { Self::from_data_u64(data as u64) }
    }

    /// Construct a descriptor from its complete architectural representation.
    #[inline(always)]
    pub unsafe fn from_data_u64(data: u64) -> Self {
        Self {
            data,
            phantom: PhantomData,
        }
    }

    /// Return the descriptor as a native pointer-sized value.
    ///
    /// This preserves the previous API. It panics if the descriptor contains
    /// bits that do not fit in `usize`; use `data_u64` for LPAE descriptors.
    #[inline(always)]
    pub fn data(&self) -> usize {
        usize::try_from(self.data).expect("descriptor does not fit in usize; use data_u64()")
    }

    /// Return the full 64-bit architectural descriptor.
    #[inline(always)]
    pub fn data_u64(&self) -> u64 {
        self.data
    }

    #[inline(always)]
    pub fn address(&self) -> Result<PhysicalAddress, PhysicalAddress> {
        let addr = PhysicalAddress::new_u64(
            ((self.data >> A::ENTRY_ADDRESS_SHIFT) & A::ENTRY_ADDRESS_MASK_U64)
                << A::PAGE_SHIFT,
        );

        if self.present() {
            Ok(addr)
        } else {
            Err(addr)
        }
    }

    #[inline(always)]
    pub fn flags(&self) -> PageFlags<A> {
        unsafe { PageFlags::from_data_u64(self.data & A::ENTRY_FLAGS_MASK_U64) }
    }

    #[inline(always)]
    pub fn set_flags(&mut self, flags: PageFlags<A>) {
        self.data &= !A::ENTRY_FLAGS_MASK_U64;
        self.data |= flags.data_u64();
    }

    #[inline(always)]
    pub fn present(&self) -> bool {
        self.data & A::ENTRY_FLAG_PRESENT_U64 != 0
    }
}
