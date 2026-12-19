use core::{marker::PhantomData, num::NonZeroU8};

use crate::{
    Arch, FrameAllocator, PageEntry, PageFlags, PageFlush, PageTable, PhysicalAddress, TableKind,
    VirtualAddress,
};

pub struct PageMapper<A, F> {
    table_kind: TableKind,
    table_addr: PhysicalAddress,
    allocator: F,
    _phantom: PhantomData<fn() -> A>,
}

impl<A: Arch, F> PageMapper<A, F> {
    unsafe fn new(table_kind: TableKind, table_addr: PhysicalAddress, allocator: F) -> Self {
        Self {
            table_kind,
            table_addr,
            allocator,
            _phantom: PhantomData,
        }
    }

    pub unsafe fn current(table_kind: TableKind, allocator: F) -> Self {
        unsafe {
            let table_addr = A::table(table_kind);
            Self::new(table_kind, table_addr, allocator)
        }
    }

    pub fn is_current(&self) -> bool {
        self.table().phys() == A::table(self.table_kind)
    }

    pub unsafe fn make_current(&self) {
        unsafe {
            A::set_table(self.table_kind, self.table_addr);
        }
    }

    pub fn table(&self) -> PageTable<A> {
        // SAFETY: The only way to initialize a PageMapper is via new(), and we assume it upholds
        // all necessary invariants for this to be safe.
        unsafe { PageTable::new(VirtualAddress::new(0), self.table_addr, A::PAGE_LEVELS - 1) }
    }

    pub fn allocator(&self) -> &F {
        &self.allocator
    }

    pub fn allocator_mut(&mut self) -> &mut F {
        &mut self.allocator
    }

    fn visit<T>(
        &self,
        virt: VirtualAddress,
        f: impl FnOnce(&mut PageTable<A>, usize) -> T,
    ) -> Option<T> {
        let mut table = self.table();
        loop {
            let i = table.index_of(virt)?;

            match (NonZeroU8::new(table.level().try_into().unwrap()), unsafe {
                table.entry(i)
            }) {
                // leaf
                (None, _) => return Some(f(&mut table, i)),
                // leaf (large/huge page)
                (Some(level), Some(entry))
                    if A::entry_is_large(level, entry.data_u64()) =>
                {
                    return Some(f(&mut table, i))
                }
                // intermediate; continue to the next-level paging structure
                _ => table = unsafe { table.next(i)? },
            }
        }
    }

    pub fn translate(&self, virt: VirtualAddress) -> Option<(PhysicalAddress, PageFlags<A>)> {
        let entry = self.visit(virt, |p1, i| unsafe { p1.entry(i) })??;
        Some((entry.address().ok()?, entry.flags()))
    }

    pub unsafe fn remap_with_full(
        &mut self,
        virt: VirtualAddress,
        f: impl FnOnce(PhysicalAddress, PageFlags<A>) -> Option<(PhysicalAddress, PageFlags<A>)>,
    ) -> Option<(PageFlags<A>, PhysicalAddress, PageFlush<A>)> {
        unsafe {
            self.visit(virt, |p1, i| {
                let old_entry = p1.entry(i)?;
                let old_phys = old_entry.address().ok()?;
                let old_flags = old_entry.flags();
                let (new_phys, new_flags) = f(old_phys, old_flags)?;
                // A remapped block must retain the alignment required by its
                // translation level (1 GiB at L1, 2 MiB at L2, 4 KiB at L3).
                let required_align = A::PAGE_SHIFT + p1.level() * A::PAGE_ENTRY_SHIFT;
                let alignment_mask = (1u64 << required_align) - 1;
                if new_phys.data_u64() & alignment_mask != 0 {
                    return None;
                }
                let new_entry = PageEntry::try_new_u64(new_phys.data_u64(), new_flags.data_u64())?;
                p1.set_entry(i, new_entry)?;
                Some((old_flags, old_phys, PageFlush::new(virt)))
            })
            .flatten()
        }
    }

    pub unsafe fn remap_with(
        &mut self,
        virt: VirtualAddress,
        map_flags: impl FnOnce(PageFlags<A>) -> PageFlags<A>,
    ) -> Option<(PageFlags<A>, PhysicalAddress, PageFlush<A>)> {
        unsafe {
            self.remap_with_full(virt, |same_phys, old_flags| {
                Some((same_phys, map_flags(old_flags)))
            })
        }
    }

    pub unsafe fn remap(
        &mut self,
        virt: VirtualAddress,
        flags: PageFlags<A>,
    ) -> Option<PageFlush<A>> {
        unsafe { self.remap_with(virt, |_| flags).map(|(_, _, flush)| flush) }
    }
}

impl<A: Arch, F: FrameAllocator> PageMapper<A, F> {
    pub unsafe fn create(table_kind: TableKind, mut allocator: F) -> Option<Self> {
        unsafe {
            let table_addr = allocator.allocate_one()?;
            let mut table = Self::new(table_kind, table_addr, allocator);

            match (table_kind, A::KERNEL_SEPARATE_TABLE) {
                (TableKind::Kernel, false) => {
                    // Pre-allocate all kernel top-level page table entries so that when
                    // the page table is copied, these entries are synced between processes.
                    let root_entries = table.table().entry_count();
                    for i in root_entries / 2..root_entries {
                        let phys = table
                            .allocator
                            .allocate_one()
                            .expect("failed to map page table");
                        let flags = A::ENTRY_FLAG_DEFAULT_TABLE_U64;
                        table.table().set_entry(
                            i,
                            PageEntry::try_new_u64(phys.data_u64(), flags)?,
                        )?;
                    }
                }
                (TableKind::User, false) => {
                    // Copy higher half (kernel) mappings
                    let active_ktable = PageMapper::current(TableKind::Kernel, ());
                    let root_entries = table.table().entry_count();
                    for i in root_entries / 2..root_entries {
                        if let Some(entry) = active_ktable.table().entry(i) {
                            table.table().set_entry(i, entry)?;
                        }
                    }
                }
                (_, true) => {
                    // There is a separate page table for the kernel. No need to copy the kernel
                    // mappings to the user page table.
                }
            }

            Some(table)
        }
    }

    pub unsafe fn map_phys(
        &mut self,
        virt: VirtualAddress,
        phys: PhysicalAddress,
        flags: PageFlags<A>,
        requested_level: u8,
    ) -> Option<PageFlush<A>> {
        unsafe {
            // TODO: verify flags have correct bits, and that these are valid for the specific
            // level

            if usize::from(requested_level) >= A::PAGE_LEVELS {
                return None;
            }

            let required_align = A::PAGE_SHIFT + usize::from(requested_level) * A::PAGE_ENTRY_SHIFT;
            assert_eq!(
                (virt.data() >> required_align) << required_align,
                virt.data(),
                "unaligned virtual address"
            );
            assert_eq!(
                (phys.data_u64() >> required_align) << required_align,
                phys.data_u64(),
                "unaligned physical address"
            );

            let mut entry = PageEntry::try_new_u64(phys.data_u64(), flags.data_u64())?;
            if let Some(level_nz) = NonZeroU8::new(requested_level) {
                entry = PageEntry::from_data_u64(A::entry_set_large(level_nz, entry.data_u64())?);
            }

            let mut table = self.table();
            loop {
                let i = table.index_of(virt)?;
                if table.level() == usize::from(requested_level) {
                    //TODO: check for overwriting entry
                    table.set_entry(i, entry)?;
                    return Some(PageFlush::new(virt));
                }

                if let Some(entry) = table.entry(i)
                    && let Some(level) = NonZeroU8::new(table.level().try_into().unwrap())
                {
                    assert!(
                        !A::entry_is_large(level, entry.data_u64()),
                        "trying to interpret huge page as subtable"
                    );
                }

                let next = match table.next(i) {
                    Some(some) => some,
                    None => {
                        let next_phys = self.allocator.allocate_one()?;
                        //TODO: correct flags?
                        let flags = A::ENTRY_FLAG_DEFAULT_TABLE_U64
                            | if virt.kind() == TableKind::User {
                                A::ENTRY_FLAG_TABLE_USER_U64
                            } else {
                                0
                            };
                        table.set_entry(
                            i,
                            PageEntry::try_new_u64(next_phys.data_u64(), flags)?,
                        )?;
                        table.next(i)?
                    }
                };
                table = next;
            }
        }
    }

    pub unsafe fn map_linearly(
        &mut self,
        phys: PhysicalAddress,
        flags: PageFlags<A>,
        requested_level: u8,
    ) -> Option<(VirtualAddress, PageFlush<A>)> {
        unsafe {
            let virt = A::phys_to_virt(phys);
            self.map_phys(virt, phys, flags, requested_level)
                .map(|flush| (virt, flush))
        }
    }

    pub unsafe fn unmap_phys(
        &mut self,
        virt: VirtualAddress,
    ) -> Option<(PhysicalAddress, u8, PageFlags<A>, PageFlush<A>)> {
        //TODO: verify virt is aligned
        let mut table = self.table();

        let unmap_parents = A::KERNEL_SEPARATE_TABLE
            || table.index_of(virt)? < table.entry_count() / 2; // Is a userspace mapping

        unsafe {
            unmap_phys_inner(virt, &mut table, unmap_parents, &mut self.allocator)
                // FIXME: may need to construct multiple page flushes if the level is higher
                .map(|(pa, lvl, pf)| (pa, lvl, pf, PageFlush::new(virt)))
        }
    }
}

unsafe fn unmap_phys_inner<A: Arch>(
    virt: VirtualAddress,
    table: &mut PageTable<A>,
    unmap_parents: bool,
    allocator: &mut impl FrameAllocator,
) -> Option<(PhysicalAddress, u8, PageFlags<A>)> {
    unsafe {
        let i = table.index_of(virt)?;
        let entry_opt = table.entry(i);

        let mut subtable = match (NonZeroU8::new(table.level().try_into().unwrap()), entry_opt) {
            (None, _) => {
                table.set_entry(i, PageEntry::new(0, 0))?;
                let entry = entry_opt?;

                return Some((entry.address().ok()?, 0, entry.flags()));
            }
            (Some(lvl), Some(entry))
                if A::entry_is_large(lvl, entry.data_u64()) =>
            {
                table.set_entry(i, PageEntry::new(0, 0))?;
                let entry = entry_opt?;

                return Some((entry.address().ok()?, lvl.get(), entry.flags()));
            }
            (Some(_), _) => table.next(i)?,
        };

        // Preserve the recursive result while still pruning an empty child
        // table when the requested leaf was never installed. This matters when
        // map_phys ran out of table frames after creating one or more ancestors.
        let res = unmap_phys_inner(virt, &mut subtable, unmap_parents, allocator);

        if unmap_parents {
            // TODO: Use a counter? This would reduce the remaining number of available bits, but could be
            // faster (benchmark is needed).
            let is_still_populated = (0..subtable.entry_count())
                .map(|j| subtable.entry(j).expect("must be within bounds"))
                .any(|e| e.present());

            if !is_still_populated {
                allocator.free_one(subtable.phys());
                table.set_entry(i, PageEntry::new(0, 0))?;
            }
        }

        res
    }
}

#[cfg(all(test, feature = "std", target_pointer_width = "64"))]
mod tests {
    use super::*;
    use crate::{arch::emulate::EmulateArch, FrameCount, FrameUsage};
    use std::vec::Vec;

    struct FailingAllocator {
        next: usize,
        attempts: usize,
        fail_at: Option<usize>,
        allocated: Vec<PhysicalAddress>,
        freed: Vec<PhysicalAddress>,
    }

    unsafe impl FrameAllocator for FailingAllocator {
        fn allocate(&mut self, count: FrameCount) -> Option<PhysicalAddress> {
            let attempt = self.attempts;
            self.attempts += 1;
            if self.fail_at == Some(attempt) {
                return None;
            }

            let address = PhysicalAddress::new(self.next);
            self.next += count.data() * EmulateArch::PAGE_SIZE;
            self.allocated.push(address);
            Some(address)
        }

        unsafe fn free(&mut self, address: PhysicalAddress, _count: FrameCount) {
            self.freed.push(address);
        }

        fn usage(&self) -> FrameUsage {
            FrameUsage::new(
                FrameCount::new(self.allocated.len() - self.freed.len()),
                FrameCount::new(128),
            )
        }
    }

    #[test]
    fn unmap_prunes_empty_tables_after_deep_mapping_failure() {
        let areas = unsafe { EmulateArch::init() };
        let first_free_page = areas[0].base;

        let allocator = FailingAllocator {
            next: first_free_page.data(),
            attempts: 0,
            fail_at: None,
            allocated: Vec::new(),
            freed: Vec::new(),
        };
        let mut mapper = unsafe {
            PageMapper::<EmulateArch, _>::create(TableKind::User, allocator)
                .expect("test page-table root allocation")
        };

        // User table creation allocated the root. Permit two intermediate
        // tables, then fail the third allocation while mapping a 4 KiB leaf.
        let next_attempt = mapper.allocator().attempts + 2;
        mapper.allocator_mut().fail_at = Some(next_attempt);

        let virt = VirtualAddress::new(0x4000);
        let phys = PhysicalAddress::new(0x100000);
        let mapped = unsafe {
            mapper.map_phys(
                virt,
                phys,
                PageFlags::<EmulateArch>::new().user(true).write(true),
                0,
            )
        };
        assert!(mapped.is_none(), "the injected page-table OOM must fail");

        // No leaf was installed, but the partial intermediate hierarchy is
        // still reachable and must be pruned by the ordinary unmap path.
        assert!(unsafe { mapper.unmap_phys(virt) }.is_none());
        assert_eq!(
            mapper.allocator().freed,
            [
                first_free_page.add(2 * EmulateArch::PAGE_SIZE),
                first_free_page.add(EmulateArch::PAGE_SIZE),
            ],
        );
    }
}

impl<A, F: core::fmt::Debug> core::fmt::Debug for PageMapper<A, F> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PageMapper")
            .field("frame", &self.table_addr)
            .field("allocator", &self.allocator)
            .finish()
    }
}
