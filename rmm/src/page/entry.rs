use core::marker::PhantomData;

use crate::{Arch, PageFlags, PhysicalAddress};

#[derive(Clone, Copy, Debug)]
pub struct PageEntry<A> {
    data: u64,
    phantom: PhantomData<A>,
}

impl<A: Arch> PageEntry<A> {
    #[inline(always)]
    pub fn new(address: u64, flags: u64) -> Self {
        Self::try_new(address, flags).expect("invalid page-table descriptor")
    }

    /// Build a descriptor without truncating a physical address or flags.
    #[inline(always)]
    pub fn try_new(address: u64, flags: u64) -> Option<Self> {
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

        Some(Self::from_data(
            (page_number << A::ENTRY_ADDRESS_SHIFT) | flags,
        ))
    }

    #[inline(always)]
    pub fn from_data(data: u64) -> Self {
        Self {
            data,
            phantom: PhantomData,
        }
    }

    #[inline(always)]
    pub fn data(&self) -> u64 {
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
        unsafe { PageFlags::from_data(self.data & A::ENTRY_FLAGS_MASK_U64) }
    }
    #[inline(always)]
    pub fn set_flags(&mut self, flags: PageFlags<A>) {
        self.data &= !A::ENTRY_FLAGS_MASK_U64;
        self.data |= flags.data();
    }

    #[inline(always)]
    pub fn present(&self) -> bool {
        self.data & A::ENTRY_FLAG_PRESENT_U64 != 0
    }
}
