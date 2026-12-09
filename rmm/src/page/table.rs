use core::{fmt, marker::PhantomData};

use crate::{page::PageEntry, Arch, PhysicalAddress, VirtualAddress};

pub struct PageTable<A> {
    base: VirtualAddress,
    phys: PhysicalAddress,
    level: usize,
    phantom: PhantomData<A>,
}

impl<A: Arch> PageTable<A> {
    pub(super) unsafe fn new(base: VirtualAddress, phys: PhysicalAddress, level: usize) -> Self {
        Self {
            base,
            phys,
            level,
            phantom: PhantomData,
        }
    }

    pub fn base(&self) -> VirtualAddress {
        self.base
    }

    pub fn phys(&self) -> PhysicalAddress {
        self.phys
    }

    pub fn level(&self) -> usize {
        self.level
    }

    /// Number of entries physically present in this level's table.
    pub fn entry_count(&self) -> usize {
        A::page_entries(self.level)
    }

    pub fn entry_base(&self, i: usize) -> Option<VirtualAddress> {
        if i < self.entry_count() {
            let level_shift = self.level * A::PAGE_ENTRY_SHIFT + A::PAGE_SHIFT;
            Some(self.base.add(i << level_shift))
        } else {
            None
        }
    }

    unsafe fn entry_virt(&self, i: usize) -> Option<VirtualAddress> {
        if i < self.entry_count() {
            Some(A::phys_to_virt(self.phys).add(i * A::PAGE_ENTRY_SIZE))
        } else {
            None
        }
    }

    pub unsafe fn entry(&self, i: usize) -> Option<PageEntry<A>> {
        unsafe {
            let addr = self.entry_virt(i)?;
            Some(PageEntry::from_data_u64(A::read_entry(addr)))
        }
    }

    pub(super) unsafe fn set_entry(&mut self, i: usize, entry: PageEntry<A>) -> Option<()> {
        unsafe {
            let addr = self.entry_virt(i)?;
            A::write_entry(addr, entry.data_u64());
            Some(())
        }
    }

    pub(super) fn index_of(&self, address: VirtualAddress) -> Option<usize> {
        // Canonicalize address first
        let address = VirtualAddress::new(address.data() & A::PAGE_ADDRESS_MASK);
        let level_shift = self.level * A::PAGE_ENTRY_SHIFT + A::PAGE_SHIFT;
        // Intentionally wraps around at last-level table to get all-ones mask on architectures
        // where addressable physical address space covers entire usized space (e.g. x86)
        let entry_count = self.entry_count();
        let level_mask = entry_count
            .wrapping_shl(level_shift as u32)
            .wrapping_sub(1);
        if address >= self.base && address <= self.base.add(level_mask) {
            Some((address.data() >> level_shift) & (entry_count - 1))
        } else {
            None
        }
    }

    pub unsafe fn next(&self, i: usize) -> Option<Self> {
        if self.level == 0 {
            return None;
        }

        unsafe {
            let next_phys = self.entry(i)?.address().ok()?;
            // Page-table memory must be directly addressable by this execution state.
            usize::try_from(next_phys.data_u64()).ok()?;
            Some(PageTable::new(
                self.entry_base(i)?,
                next_phys,
                self.level - 1,
            ))
        }
    }

    pub fn debug_entries(&self, f: impl Fn(fmt::Arguments<'_>)) {
        for i in 0..self.entry_count() {
            if let Some(entry) = unsafe { self.entry(i) }
                && entry.present()
            {
                f(format_args!("{}: {:X}", i, entry.data_u64()));
            }
        }
    }
}


#[cfg(test)]
mod tests {
    use super::PageTable;
    use crate::{armv7::Armv7LpaeArch, Arch, PhysicalAddress, VirtualAddress};

    #[test]
    fn lpae_uses_level_specific_table_geometry() {
        let l1 = unsafe {
            PageTable::<Armv7LpaeArch>::new(
                VirtualAddress::new(0),
                PhysicalAddress::new(0),
                2,
            )
        };
        assert_eq!(l1.entry_count(), 4);
        assert_eq!(l1.index_of(VirtualAddress::new(0x0000_0000)), Some(0));
        assert_eq!(l1.index_of(VirtualAddress::new(0x4000_0000)), Some(1));
        assert_eq!(l1.index_of(VirtualAddress::new(0x8000_0000)), Some(2));
        assert_eq!(l1.index_of(VirtualAddress::new(0xC000_0000)), Some(3));

        let l2 = unsafe {
            PageTable::<Armv7LpaeArch>::new(
                VirtualAddress::new(0x8000_0000),
                PhysicalAddress::new(0),
                1,
            )
        };
        assert_eq!(l2.entry_count(), 512);
        assert_eq!(l2.index_of(VirtualAddress::new(0x8020_0000)), Some(1));

        let l3 = unsafe {
            PageTable::<Armv7LpaeArch>::new(
                VirtualAddress::new(0x8020_0000),
                PhysicalAddress::new(0),
                0,
            )
        };
        assert_eq!(l3.entry_count(), 512);
        assert_eq!(l3.index_of(VirtualAddress::new(0x8020_1000)), Some(1));
        assert_eq!(Armv7LpaeArch::PAGE_ENTRY_SIZE, 8);
    }
}
