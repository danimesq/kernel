#[cfg(dtb)]
pub mod irqchip;
pub mod serial;

#[cfg(dtb)]
use crate::dtb::irqchip::IrqCell;
use crate::startup::memory::{register_memory_region, BootloaderMemoryKind};
use core::slice;
use fdt::{
    properties::{
        cells::{AddressCells, CellSizes, SizeCells},
        interrupts::InterruptController,
        ranges::Ranges,
        reg::{Reg, RegEntry},
        Compatible, Status,
    },
    FdtError,
};
use rmm::PhysicalAddress;
use spin::once::Once;

/// Represents the in-memory DTB (DeviceTree) binary.
pub static DTB_BINARY: Once<&'static [u8]> = Once::new();

pub fn global_dtb() -> Option<Result<Fdt<'static>, FdtError>> {
    let dtb = *DTB_BINARY.get()?;
    let data32 = unsafe { slice::from_raw_parts(dtb.as_ptr() as *const u32, dtb.len() / 4) };
    Some(fdt::Fdt::new(data32))
}

type FdtParser<'a> = (
    fdt::parsing::aligned::AlignedParser<'a>,
    fdt::parsing::Panic,
);
pub(crate) type Fdt<'a> = fdt::Fdt<'a, FdtParser<'a>>;
pub(crate) type FdtNode<'a> = fdt::nodes::Node<'a, FdtParser<'a>>;

type FallibleFdtParser<'a> = (
    fdt::parsing::aligned::AlignedParser<'a>,
    fdt::parsing::NoPanic,
);
pub(crate) type FallibleFdt<'a> = fdt::Fdt<'a, FallibleFdtParser<'a>>;
pub(crate) type FallibleFdtNode<'a> = fdt::nodes::Node<'a, FallibleFdtParser<'a>>;

/// Build a non-panicking parser over the same immutable DTB supplied at boot.
/// The kernel keeps the regular parser for established call sites, while
/// security-sensitive discovery can walk this view and handle malformed trees.
pub(crate) fn fallible_global_dtb(
) -> Option<Result<FallibleFdt<'static>, FdtError>> {
    let dtb = *DTB_BINARY.get()?;
    let data32 = unsafe { slice::from_raw_parts(dtb.as_ptr() as *const u32, dtb.len() / 4) };
    Some(fdt::Fdt::new_fallible(data32))
}


/// Initializes the DTB from the provided base address and size.
///
/// # Safety
///
/// Caller must ensure the base address and size reference valid memory.
///
/// The referenced memory must contain a valid DTB for the underlying system.
///
/// The referenced memory must **not** be mutated for the duration of kernel run-time.
#[cfg_attr(not(dtb), expect(dead_code))]
pub unsafe fn init(dtb: Option<(usize, usize)>) {
    let mut initialized = false;
    DTB_BINARY.call_once(|| {
        initialized = true;

        if let Some((dtb_base, dtb_size)) = dtb {
            // SAFETY: `dtb_base` + `dtb_size` reference valid memory due to caller invariants
            unsafe { slice::from_raw_parts(dtb_base as *const u8, dtb_size) }
        } else {
            &[]
        }
    });
    if !initialized {
        println!("DTB_BINARY INIT TWICE!");
    }
}

#[cfg_attr(not(dtb), expect(dead_code))]
pub fn travel_interrupt_ctrl(_fdt: &Fdt) {
    let Some(Ok(fdt)) = fallible_global_dtb() else {
        warn!("cannot inspect interrupt controllers: global FDT is invalid");
        return;
    };
    let Ok(nodes) = fdt.all_nodes() else {
        warn!("cannot inspect interrupt controllers: malformed FDT node tree");
        return;
    };

    for entry in nodes {
        let Ok((_id, node)) = entry else {
            warn!("stopping interrupt-controller diagnostics at malformed FDT node");
            return;
        };
        let marker = match node.raw_property("interrupt-controller") {
            Ok(Some(property)) => property.value,
            Ok(None) => continue,
            Err(_) => {
                warn!("ignoring interrupt controller with malformed marker property");
                continue;
            }
        };
        if !marker.is_empty() {
            warn!("ignoring malformed non-empty interrupt-controller marker");
            continue;
        }

        let compatible = node
            .raw_property("compatible")
            .ok()
            .flatten()
            .and_then(|property| property.value.split(|byte| *byte == 0).next())
            .and_then(|value| core::str::from_utf8(value).ok())
            .unwrap_or("<invalid-compatible>");
        let name = node.name().map(|value| value.name).unwrap_or("<invalid-node>");
        let phandle = fallible_node_phandle(&node).unwrap_or(u32::MAX);
        let cells = fallible_u32_property(&node, "#interrupt-cells").unwrap_or(0);

        debug!(
            "{}, compatible = {}, #interrupt-cells = 0x{:08x}, phandle = 0x{:08x}",
            name, compatible, cells, phandle,
        );

        if let Ok(Some(parent)) = node.raw_property("interrupt-parent") {
            if let Ok(bytes) = <[u8; 4]>::try_from(parent.value) {
                debug!("interrupt-parent = 0x{:08x}", u32::from_be_bytes(bytes));
            } else {
                warn!("interrupt controller has a malformed interrupt-parent");
            }
        }
        if let Ok(Some(interrupts)) = node.raw_property("interrupts") {
            debug!("interrupts begin:");
            for chunk in interrupts.value.chunks_exact(4) {
                let cell = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                debug!("0x{:08x}, ", cell);
            }
            debug!("interrupts end");
        }
    }
}

fn cells_to_usize(bytes: &[u8], cells: usize) -> Option<usize> {
    let value = match cells {
        1 => u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?) as u64,
        2 => u64::from_be_bytes(bytes.get(..8)?.try_into().ok()?),
        _ => return None,
    };

    usize::try_from(value).ok()
}

fn explicit_cell_sizes(node: FdtNode<'_>) -> Option<CellSizes> {
    Some(CellSizes {
        address_cells: node.property::<AddressCells>()?.0,
        size_cells: node.property::<SizeCells>()?.0,
    })
}

fn visit_fdt_memory_reservations(dt: &Fdt, raw_data: &[u8], visit: &mut impl FnMut(usize, usize)) {
    const FDT_HEADER_SIZE: usize = 10 * size_of::<u32>();
    const STRUCTURE_BLOCK_OFFSET_FIELD: usize = 8;
    const RESERVATION_MAP_OFFSET_FIELD: usize = 16;
    const RESERVATION_ENTRY_SIZE: usize = 2 * size_of::<u64>();

    let data = &raw_data[..dt.total_size()];
    let read_offset = |field: usize| -> Option<usize> {
        let bytes: [u8; 4] = data
            .get(field..field.checked_add(size_of::<u32>())?)?
            .try_into()
            .ok()?;
        usize::try_from(u32::from_be_bytes(bytes)).ok()
    };
    let Some(mut offset) = read_offset(RESERVATION_MAP_OFFSET_FIELD) else {
        warn!("invalid FDT memory reservation map offset");
        return;
    };
    let Some(structure_offset) = read_offset(STRUCTURE_BLOCK_OFFSET_FIELD) else {
        warn!("invalid FDT structure block offset");
        return;
    };

    // Parse this directly instead of using `Fdt::memory_reservations()`: the
    // pinned fdt implementation slices at `off_mem_rsvmap` without first
    // checking that the offset is within the DTB buffer.
    if offset < FDT_HEADER_SIZE
        || offset % size_of::<u64>() != 0
        || structure_offset > data.len()
        || offset > structure_offset
    {
        warn!("invalid FDT memory reservation map bounds");
        return;
    }
    let Some(reservations) = data.get(offset..structure_offset) else {
        warn!("invalid FDT memory reservation map bounds");
        return;
    };
    offset = 0;

    loop {
        let Some(end) = offset.checked_add(RESERVATION_ENTRY_SIZE) else {
            warn!("invalid FDT memory reservation map");
            return;
        };
        let Some(entry) = reservations.get(offset..end) else {
            warn!("unterminated FDT memory reservation map");
            return;
        };
        let address = u64::from_be_bytes(entry[..8].try_into().unwrap());
        let size = u64::from_be_bytes(entry[8..].try_into().unwrap());

        if address == 0 && size == 0 {
            return;
        }

        match (usize::try_from(address), usize::try_from(size)) {
            (Ok(address), Ok(size)) if address.checked_add(size).is_some() => {
                if size != 0 {
                    visit(address, size);
                }
            }
            _ => {
                warn!(
                    "unsupported FDT memory reservation 0x{:016x} size 0x{:016x}",
                    address, size
                );
            }
        }

        offset = end;
    }
}

fn reserved_memory_node_is_available(node: FdtNode<'_>) -> bool {
    matches!(node.property::<Status>(), None | Some(Status::OKAY))
}

/// Visit a dynamically declared region whose allocation is nevertheless fully
/// determined by its `alloc-ranges` property.
///
/// A `size` property normally describes a pool that the operating system must
/// allocate at run time, so reserving an arbitrary part of `alloc-ranges` would
/// be wrong. A single range with precisely that size is different: there is
/// only one possible allocation, making it a fixed firmware carve-out in
/// practice. This is used by Amlogic's `linux,secmon` DT nodes.
fn visit_exact_dynamic_reserved_memory_range(
    node: FdtNode<'_>,
    cell_sizes: CellSizes,
    visit: &mut impl FnMut(usize, usize),
) -> bool {
    let Some(size_property) = node.raw_property("size") else {
        return false;
    };
    let Some(size_bytes) = cell_sizes.size_cells.checked_mul(size_of::<u32>()) else {
        warn!("invalid reserved-memory size property for {}", node.name());
        return false;
    };
    if size_property.value.len() != size_bytes {
        warn!("invalid reserved-memory size property for {}", node.name());
        return false;
    }
    let Some(size) = cells_to_usize(size_property.value, cell_sizes.size_cells) else {
        warn!("unsupported reserved-memory size for {}", node.name());
        return false;
    };

    let Some(alloc_ranges) = node.raw_property("alloc-ranges") else {
        return false;
    };
    let Some(stride_cells) = cell_sizes.address_cells.checked_add(cell_sizes.size_cells) else {
        warn!(
            "invalid reserved-memory alloc-ranges property for {}",
            node.name()
        );
        return false;
    };
    let Some(stride) = stride_cells.checked_mul(size_of::<u32>()) else {
        warn!(
            "invalid reserved-memory alloc-ranges property for {}",
            node.name()
        );
        return false;
    };
    let Some(address_bytes) = cell_sizes.address_cells.checked_mul(size_of::<u32>()) else {
        warn!(
            "invalid reserved-memory alloc-ranges property for {}",
            node.name()
        );
        return false;
    };

    // Multiple ranges, or a range larger than `size`, leave the allocation
    // address unspecified and must remain available to a future CMA allocator.
    if stride == 0 || alloc_ranges.value.len() != stride {
        return false;
    }
    let Some(address) = cells_to_usize(
        &alloc_ranges.value[..address_bytes],
        cell_sizes.address_cells,
    ) else {
        warn!(
            "unsupported reserved-memory allocation address for {}",
            node.name()
        );
        return false;
    };
    let Some(range_size) =
        cells_to_usize(&alloc_ranges.value[address_bytes..], cell_sizes.size_cells)
    else {
        warn!(
            "unsupported reserved-memory allocation size for {}",
            node.name()
        );
        return false;
    };

    if size == 0 || range_size != size || address.checked_add(size).is_none() {
        return false;
    }

    debug!(
        "reserving exact dynamic memory {} 0x{:08x} size 0x{:08x}",
        node.name(),
        address,
        size
    );
    visit(address, size);
    true
}

/// Remove firmware and device-tree carve-outs from the physical allocator.
///
/// The FDT reservation map and `reg` properties below `/reserved-memory`
/// describe fixed allocations. Dynamic nodes are left for a future CMA
/// allocator, except when a single exact `alloc-ranges` makes their address
/// unambiguous.
fn visit_fixed_reserved_memory_ranges(
    dt: &Fdt,
    raw_data: &[u8],
    mut visit: impl FnMut(usize, usize),
) {
    visit_fdt_memory_reservations(dt, raw_data, &mut visit);

    let Some(reserved_memory) = dt.find_node("/reserved-memory") else {
        return;
    };
    let Some(cell_sizes) = explicit_cell_sizes(reserved_memory) else {
        warn!("invalid /reserved-memory cell sizes; ignoring its children");
        return;
    };
    let Some(root) = dt.find_node("/") else {
        warn!("missing root node; ignoring /reserved-memory children");
        return;
    };
    let Some(root_cell_sizes) = explicit_cell_sizes(root) else {
        warn!("invalid root cell sizes; ignoring /reserved-memory children");
        return;
    };
    let valid_cell_sizes = cell_sizes.address_cells == root_cell_sizes.address_cells
        && cell_sizes.size_cells == root_cell_sizes.size_cells;
    let valid_ranges = reserved_memory
        .property::<Ranges>()
        .is_some_and(|ranges| ranges.iter::<usize, usize, usize>().next().is_none());

    if !valid_cell_sizes || !valid_ranges {
        warn!("invalid /reserved-memory node format; ignoring its children");
        return;
    }

    for child in reserved_memory.children() {
        if !reserved_memory_node_is_available(child) {
            continue;
        }

        if let Some(regions) = child.property::<Reg>() {
            for reg in regions.iter::<usize, usize>() {
                visit(reg.unwrap().address, reg.unwrap().len);
            }
        } else if child.raw_property("size").is_some() {
            if !visit_exact_dynamic_reserved_memory_range(child, cell_sizes, &mut visit) {
                // TODO: register dynamic reserved-memory pools once a CMA allocator exists.
                debug!(
                    "dynamic reserved-memory node {}; ignoring it until allocation is supported",
                    child.name()
                );
            }
        } else {
            warn!(
                "reserved-memory node {} has neither reg nor size; ignoring it",
                child.name()
            );
        }
    }
}

/// Remove fixed firmware and device-tree carve-outs from the physical allocator.
pub fn register_fixed_reserved_memory_ranges(dt: &Fdt, raw_data: &[u8]) {
    visit_fixed_reserved_memory_ranges(dt, raw_data, |address, size| {
        register_memory_region(address, size, BootloaderMemoryKind::Reserved);
    });
}

pub fn register_dev_memory_ranges(dt: &Fdt) {
    if cfg!(target_arch = "aarch64") {
        // work around for qemu-arm64
        // dev mem: 128MB - 1GB, see https://github.com/qemu/qemu/blob/master/hw/arm/virt.c for details
        let root_node = dt.root();
        let is_qemu_virt = root_node.model().contains("linux,dummy-virt");

        if is_qemu_virt {
            register_memory_region(0x08000000, 0x08000000, BootloaderMemoryKind::Device);
            register_memory_region(0x10000000, 0x30000000, BootloaderMemoryKind::Device);
            return;
        }
    }

    if let Some(soc_node) = dt.find_node("/soc") {
        if let Some(reg) = soc_node.ranges() {
            for chunk in reg.iter::<usize, usize, usize>() {
                let Ok(chunk) = chunk else {
                    continue;
                };
                debug!(
                    "dev mem 0x{:08x} 0x{:08x} 0x{:08x}",
                    chunk.child_bus_address, chunk.parent_bus_address, chunk.len,
                );

                /*TODO: soc memory may contain all free memory!
                register_memory_region(
                    chunk.parent_bus_address,
                    chunk.size,
                    BootloaderMemoryKind::Device,
                );*/
            }
        } else {
            warn!("devicetree /soc has no ranges");
        }

        // also add direct /soc children because they might not be shown in
        // ranges (an identity-mapped bus may have empty ranges)
        for device in soc_node.children() {
            if let Some(reg) = device.fallible().reg().ok().flatten() {
                for entry in reg.iter::<usize, usize>() {
                    let Ok(entry) = entry else {
                        continue;
                    };
                    let addr = entry.address;
                    let len = entry.len;
                    if let Some(mapped_addr) = get_mmio_address(dt, &device, &entry) {
                        debug!(
                            "soc device {} 0x{:08x} -> 0x{:08x} len 0x{:08x}",
                            device.name(),
                            addr,
                            mapped_addr,
                            len
                        );
                        register_memory_region(mapped_addr, len, BootloaderMemoryKind::Device);
                    }
                }
            }
        }
    } else {
        warn!("failed to find /soc in devicetree");
    }

    // The selected console may be below a nested bus whose own `reg` range
    // does not cover all children. Register the exact translated range so it
    // remains mapped after the boot-time identity map is replaced.
    if let Some((address, size, _, _, _)) = diag_uart_range(dt) {
        debug!(
            "diagnostic UART 0x{:08x} size 0x{:08x}",
            address.data(),
            size
        );
        register_memory_region(address.data(), size, BootloaderMemoryKind::Device);
    }

    // Interrupt controllers are not required to live below /soc. Some
    // devicetrees place the primary GIC directly below the root node, so its
    // register ranges would otherwise be absent from the kernel physmap.
    if let Some(root) = dt.find_node("/") {
        for controller in root
            .children()
            .iter()
            .filter(|node| node.fallible().property::<InterruptController>().ok().flatten().is_some())
        {
            let Some(regions) = controller.fallible().reg().ok().flatten() else {
                continue;
            };
            for region in regions.iter::<usize, usize>() {
                let Ok(region) = region else {
                    continue;
                };
                let Some(address) = translate_mmio_address(dt, &controller, &region) else {
                    continue;
                };
                let len = region.len;
                debug!(
                    "root interrupt controller {} 0x{:08x} len 0x{:08x}",
                    controller.name(),
                    address,
                    len
                );
                register_memory_region(address, len, BootloaderMemoryKind::Device);
            }
        }
    }
}

fn translate_bus_address(bus: FdtNode<'_>, address: usize, size: usize) -> Option<usize> {
    let ranges = bus.fallible().ranges().ok().flatten()?;
    if ranges.iter::<usize, usize, usize>().next().is_none() {
        return Some(address);
    }

    let last_offset = size.saturating_sub(1);
    for range in ranges.iter::<usize, usize, usize>() {
        let range = range.ok()?;
        let Some(offset) = address.checked_sub(range.child_bus_address) else {
            continue;
        };
        if offset < range.len && last_offset < range.len - offset {
            return range.parent_bus_address.checked_add(offset);
        }
    }
    None
}

fn translate_from_subtree(
    bus_or_device: FdtNode<'_>,
    target: FdtNode<'_>,
    address: usize,
    size: usize,
) -> Option<usize> {
    if bus_or_device.id() == target.id() {
        return Some(address);
    }

    for child in bus_or_device.children() {
        if let Some(child_address) = translate_from_subtree(child, target, address, size) {
            // `bus_or_device` is the bus parent of the subtree that matched.
            return translate_bus_address(bus_or_device, child_address, size);
        }
    }
    None
}

/// Translate a device's bus-relative `reg` address through every ancestor's
/// `ranges` property until it reaches the CPU physical address space.
pub fn translate_mmio_address(
    fdt: &Fdt,
    device: &FdtNode,
    region: &RegEntry<usize, usize>,
) -> Option<usize> {
    /* DT spec 2.3.8 "ranges":
     * The ranges property provides a means of defining a mapping or translation between
     * the address space of the bus (the child address space) and the address space of the bus
     * node’s parent (the parent address space).
     * If the property is defined with an <empty> value, it specifies that the parent and child
     * address space is identical, and no address translation is required.
     * If the property is not present in a bus node, it is assumed that no mapping exists between
     * children of the node and the parent address space.
     */

    let address = region.address;
    let len = region.len;
    let root = fdt.find_node("/")?;

    // The root is already the CPU address space, so only its children perform
    // translations. This also supports devices that are not under `/soc`.
    for child in root.children() {
        if let Some(translated) = translate_from_subtree(child, *device, address, len) {
            translated.checked_add(len.saturating_sub(1))?;
            return Some(translated);
        }
    }
    None
}

// FIXME return PhysicalAddress
pub fn get_mmio_address(
    fdt: &Fdt,
    _device: &FdtNode,
    region: &RegEntry<usize, usize>,
) -> Option<usize> {
    let mut mapped_addr = region.address;
    let len = region.len.saturating_sub(1);
    let last_address = mapped_addr.saturating_add(len);
    if let Some(parent) = fdt.find_node("/soc") {
        let mut ranges = parent
            .ranges()
            .map(|ranges| ranges.iter::<usize, usize, usize>())?
            .map(|range| range.unwrap())
            .peekable();
        if ranges.peek().is_some() {
            let parent_range = ranges.find(|range| {
                range.child_bus_address <= mapped_addr
                    && last_address - range.child_bus_address <= range.len
            })?;
            mapped_addr = parent_range
                .parent_bus_address
                .checked_add(mapped_addr - parent_range.child_bus_address)?;
            let _ = mapped_addr.checked_add(len)?;
        }
    }
    Some(mapped_addr)
}

/// Translate an MMIO range and convert its physical address into the ARMv7
/// direct-map virtual address using the target's 32-bit address ceiling.
///
/// The explicit ceiling matters in host tests: a 64-bit test process must not
/// accidentally accept a virtual range that would wrap on AArch32.
pub(crate) fn translate_armv7_mmio_address_fallible(
    fdt: &FallibleFdt<'_>,
    device: &FallibleFdtNode<'_>,
    region: &RegEntry<usize, usize>,
    phys_offset: usize,
) -> Result<Option<usize>, FdtError> {
    let Some(physical_address) = translate_mmio_address_fallible(fdt, device, region)? else {
        return Ok(None);
    };

    let last_offset = region
        .len
        .checked_sub(1)
        .ok_or(FdtError::InvalidPropertyValue)?;
    let virtual_address = phys_offset
        .checked_add(physical_address)
        .filter(|address| *address <= u32::MAX as usize)
        .ok_or(FdtError::InvalidPropertyValue)?;
    virtual_address
        .checked_add(last_offset)
        .filter(|address| *address <= u32::MAX as usize)
        .ok_or(FdtError::InvalidPropertyValue)?;

    Ok(Some(virtual_address))
}

/// Translate an MMIO range using only the NoPanic FDT parser.
///
/// Unlike the legacy helper, every node walk, property read and range decode
/// returns an error instead of entering the FDT crate's panic mode.
pub(crate) fn translate_mmio_address_fallible(
    fdt: &FallibleFdt<'_>,
    device: &FallibleFdtNode<'_>,
    region: &RegEntry<usize, usize>,
) -> Result<Option<usize>, FdtError> {
    fn translate_bus(
        bus: FallibleFdtNode<'_>,
        address: usize,
        size: usize,
    ) -> Result<Option<usize>, FdtError> {
        // Validate the complete raw property before using RangesIter. The
        // pinned fdt crate stops iteration at an incomplete trailing record,
        // which could otherwise make malformed input look like a shorter,
        // valid ranges table.
        let Some(raw_ranges) = bus.raw_property("ranges")? else {
            return Ok(None);
        };
        let child_cells = bus.property::<CellSizes>()?.unwrap_or_default();
        let parent = bus.parent().ok_or(FdtError::MissingParent)?;
        let parent_address_cells = parent
            .property::<AddressCells>()?
            .unwrap_or_default()
            .0;
        let cells_per_entry = child_cells
            .address_cells
            .checked_add(parent_address_cells)
            .and_then(|cells| cells.checked_add(child_cells.size_cells))
            .ok_or(FdtError::InvalidPropertyValue)?;
        let bytes_per_entry = cells_per_entry
            .checked_mul(4)
            .filter(|bytes| *bytes != 0)
            .ok_or(FdtError::InvalidPropertyValue)?;
        if raw_ranges.value.len() % bytes_per_entry != 0 {
            return Err(FdtError::InvalidPropertyValue);
        }

        let ranges = bus
            .ranges()?
            .ok_or(FdtError::InvalidPropertyValue)?;
        let size_last_offset = size
            .checked_sub(1)
            .ok_or(FdtError::InvalidPropertyValue)?;

        let mut saw_range = false;
        for range in ranges.iter::<usize, usize, usize>() {
            saw_range = true;
            let range = range.map_err(|_| FdtError::CollectCellsError)?;
            let range_last_offset = range
                .len
                .checked_sub(1)
                .ok_or(FdtError::InvalidPropertyValue)?;

            // Reject address windows whose inclusive end cannot be represented.
            range
                .child_bus_address
                .checked_add(range_last_offset)
                .ok_or(FdtError::InvalidPropertyValue)?;
            range
                .parent_bus_address
                .checked_add(range_last_offset)
                .ok_or(FdtError::InvalidPropertyValue)?;

            let Some(offset) = address.checked_sub(range.child_bus_address) else {
                continue;
            };
            if offset > range_last_offset
                || size_last_offset > range_last_offset - offset
            {
                continue;
            }

            let translated = range
                .parent_bus_address
                .checked_add(offset)
                .ok_or(FdtError::InvalidPropertyValue)?;
            translated
                .checked_add(size_last_offset)
                .ok_or(FdtError::InvalidPropertyValue)?;
            return Ok(Some(translated));
        }

        // An explicitly empty ranges property means identity translation.
        if !saw_range {
            address
                .checked_add(size_last_offset)
                .ok_or(FdtError::InvalidPropertyValue)?;
            return Ok(Some(address));
        }
        Ok(None)
    }

    fn translate_subtree(
        bus_or_device: FallibleFdtNode<'_>,
        target: FallibleFdtNode<'_>,
        address: usize,
        size: usize,
    ) -> Result<Option<usize>, FdtError> {
        if bus_or_device.id() == target.id() {
            return Ok(Some(address));
        }

        let children = bus_or_device.children()?;
        for child in children.iter() {
            let child = child?;
            if let Some(child_address) =
                translate_subtree(child, target, address, size)?
            {
                return translate_bus(bus_or_device, child_address, size);
            }
        }
        Ok(None)
    }

    let size_last_offset = region
        .len
        .checked_sub(1)
        .ok_or(FdtError::InvalidPropertyValue)?;
    region
        .address
        .checked_add(size_last_offset)
        .ok_or(FdtError::InvalidPropertyValue)?;

    let root = fdt
        .find_node("/")?
        .ok_or(FdtError::MissingRequiredNode("/"))?;

    for child in root.children()?.iter() {
        let child = child?;
        if let Some(address) =
            translate_subtree(child, *device, region.address, region.len)?
        {
            address
                .checked_add(region.len.saturating_sub(1))
                .ok_or(FdtError::InvalidPropertyValue)?;
            return Ok(Some(address));
        }
    }

    Ok(None)
}

/// Read the first two register regions from a node using only fallible FDT decoding.
///
/// GICv2 needs at least the distributor and CPU-interface regions. Keep this
/// parser helper free of MMIO access so valid and malformed `reg` layouts can
/// be exercised by host tests.
pub(crate) fn first_two_fallible_reg_entries(
    node: &FallibleFdtNode<'_>,
) -> Result<(RegEntry<usize, usize>, RegEntry<usize, usize>), FdtError> {
    let registers = node
        .reg()?
        .ok_or(FdtError::InvalidPropertyValue)?;
    let mut registers = registers.iter::<usize, usize>();

    let distributor = registers
        .next()
        .ok_or(FdtError::InvalidPropertyValue)??;
    let cpu_interface = registers
        .next()
        .ok_or(FdtError::InvalidPropertyValue)??;

    Ok((distributor, cpu_interface))
}

/// Compare one complete, NUL-terminated FDT string property with an expected value.
pub(crate) fn fdt_string_equals(value: &[u8], expected: &[u8]) -> bool {
    value.strip_suffix(&[0]) == Some(expected)
}

/// Search a bounded, NUL-terminated FDT string list.
///
/// Returns `None` for an empty, unterminated or internally empty list so callers
/// can reject malformed input instead of accepting a valid-looking prefix.
pub(crate) fn fdt_string_list_contains(value: &[u8], expected: &[&[u8]]) -> Option<bool> {
    let payload = value.strip_suffix(&[0])?;
    if payload.is_empty() {
        return None;
    }

    let mut found = false;
    for entry in payload.split(|byte| *byte == 0) {
        if entry.is_empty() {
            return None;
        }
        found |= expected.contains(&entry);
    }
    Some(found)
}

/// Read a raw FDT property through the parser's fallible mode. This avoids
/// routing malformed property data through the repository's panic-mode alias.
pub(crate) fn fallible_raw_property_value<'a>(
    node: &FdtNode<'a>,
    name: &str,
) -> Result<Option<&'a [u8]>, FdtError> {
    node.fallible()
        .raw_property(name)
        .map(|property| property.map(|property| property.value))
}

pub(crate) fn raw_property_value<'a>(node: &FdtNode<'a>, name: &str) -> Option<&'a [u8]> {
    fallible_raw_property_value(node, name).ok().flatten()
}

/// Read a single big-endian 32-bit FDT property without invoking a
/// panic-mode typed-property decoder.
pub(crate) fn raw_u32_property(node: &FdtNode<'_>, name: &str) -> Option<u32> {
    let value = raw_property_value(node, name)?;
    let bytes: [u8; 4] = value.try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

pub(crate) fn node_phandle(node: &FdtNode<'_>) -> Option<u32> {
    let standard = raw_u32_property(node, "phandle");
    let legacy = raw_u32_property(node, "linux,phandle");
    match (standard, legacy) {
        (Some(a), Some(b)) if a != b => None,
        (Some(value), _) | (_, Some(value)) if value != 0 && value != u32::MAX => Some(value),
        _ => None,
    }
}

/// Resolve exactly one node for a phandle. Duplicate phandles are malformed
/// and are rejected instead of silently selecting the first match.
fn fallible_u32_property(node: &FallibleFdtNode<'_>, name: &str) -> Option<u32> {
    let property = node.raw_property(name).ok().flatten()?;
    let bytes: [u8; 4] = property.value.try_into().ok()?;
    Some(u32::from_be_bytes(bytes))
}

fn fallible_node_phandle(node: &FallibleFdtNode<'_>) -> Option<u32> {
    let standard = fallible_u32_property(node, "phandle");
    let legacy = fallible_u32_property(node, "linux,phandle");
    match (standard, legacy) {
        (Some(a), Some(b)) if a != b => None,
        (Some(value), _) | (_, Some(value)) if value != 0 && value != u32::MAX => Some(value),
        _ => None,
    }
}

/// Resolve a phandle by walking the same global DTB through the non-panicking
/// parser. The original FDT argument preserves the existing call contract.
pub(crate) fn resolve_interrupt_phandle<'a>(
    fdt: &Fdt<'a>,
    phandle: u32,
) -> Option<FdtNode<'a>> {
    if phandle == 0 || phandle == u32::MAX {
        return None;
    }

    // First resolve the phandle using the non-panicking parser. Store only the
    // stable node ID, then retrieve that node from the caller's FDT view so the
    // returned node retains exactly the tree lifetime supplied by the caller.
    let fallible_fdt = fallible_global_dtb()?.ok()?;
    let nodes = fallible_fdt.all_nodes().ok()?;
    let mut resolved_id = None;

    for entry in nodes {
        let (_, candidate) = entry.ok()?;
        if fallible_node_phandle(&candidate) == Some(phandle) {
            if resolved_id.is_some() {
                return None;
            }
            resolved_id = Some(candidate.id());
        }
    }

    let resolved_id = resolved_id?;
    for (_, candidate) in fdt.all_nodes() {
        if candidate.id() == resolved_id {
            return Some(candidate);
        }
    }

    None
}

#[cfg_attr(not(dtb), expect(dead_code))]
pub fn interrupt_parent<'a>(fdt: &Fdt<'a>, node: FdtNode<'a>) -> Option<FdtNode<'a>> {
    // Explicit properties take precedence. A malformed explicit value fails
    // closed rather than falling back to a different interrupt domain.
    match fallible_raw_property_value(&node, "interrupt-parent") {
        Ok(Some(_)) => {
            let phandle = raw_u32_property(&node, "interrupt-parent")?;
            return resolve_interrupt_phandle(fdt, phandle);
        }
        Ok(None) => {}
        Err(_) => return None,
    }

    // The pinned fdt crate's typed InterruptParent parser does not follow an
    // ancestor's explicit interrupt-parent. Walk the actual ancestry and
    // decode each raw property without its panic-mode typed parser.
    let mut ancestor = node.parent()?;
    loop {
        match fallible_raw_property_value(&ancestor, "interrupt-parent") {
            Ok(Some(_)) => {
                let phandle = raw_u32_property(&ancestor, "interrupt-parent")?;
                return resolve_interrupt_phandle(fdt, phandle);
            }
            Ok(None) => {}
            Err(_) => return None,
        }
        let Some(parent) = ancestor.parent() else {
            break;
        };
        ancestor = parent;
    }

    // With no explicit provider, Device Tree defaults to the immediate parent.
    node.parent()
}

/// Return the phandle of the same inherited provider used by the
/// interrupt-specifier decoder, so IRQ translation cannot resolve a
/// different controller from the one that supplied #interrupt-cells.
pub(crate) fn interrupt_parent_phandle<'a>(
    fdt: &Fdt<'a>,
    node: FdtNode<'a>,
) -> Option<u32> {
    let parent = interrupt_parent(fdt, node)?;
    node_phandle(&parent)
}

#[cfg(dtb)]
pub(crate) fn decode_legacy_interrupt(bytes: &[u8], cells: usize, idx: usize) -> Option<IrqCell> {
    if !(1..=3).contains(&cells) {
        return None;
    }
    let specifier_size = cells.checked_mul(core::mem::size_of::<u32>())?;
    if bytes.len() % specifier_size != 0 {
        return None;
    }

    let start = idx.checked_mul(specifier_size)?;
    let specifier = bytes.get(start..start.checked_add(specifier_size)?)?;
    let read_cell = |cell: usize| {
        let offset = cell.checked_mul(4)?;
        let bytes: [u8; 4] = specifier.get(offset..offset.checked_add(4)?)?.try_into().ok()?;
        Some(u32::from_be_bytes(bytes))
    };

    match cells {
        1 => Some(IrqCell::L1(read_cell(0)?)),
        2 => Some(IrqCell::L2(read_cell(0)?, read_cell(1)?)),
        3 => Some(IrqCell::L3(
            read_cell(0)?,
            read_cell(1)?,
            read_cell(2)?,
        )),
        _ => None,
    }
}

#[cfg(dtb)]
pub fn get_interrupt<'a>(fdt: &Fdt<'a>, node: &FdtNode<'a>, idx: usize) -> Option<IrqCell> {
    // interrupts-extended has its own per-entry phandles and takes precedence
    // over the legacy property. This ARMv7 timer path does not decode it yet.
    if raw_property_value(node, "interrupts-extended").is_some() {
        return None;
    }
    let interrupts = raw_property_value(node, "interrupts")?;
    let parent = interrupt_parent(fdt, *node)?;

    // This decoder currently supports direct interrupt-controller providers
    // such as the GIC, not arbitrary interrupt nexuses with interrupt-map.
    if !raw_property_value(&parent, "interrupt-controller").is_some_and(|value| value.is_empty()) {
        return None;
    }
    let cells = usize::try_from(raw_u32_property(&parent, "#interrupt-cells")?).ok()?;
    decode_legacy_interrupt(interrupts, cells, idx)
}

pub fn diag_uart_node<'a>(dtb: &Fdt<'a>) -> Option<FdtNode<'a>> {
    Some(dtb.root().chosen().stdout()?.node)
}

pub fn diag_uart_params<'a>(dtb: &Fdt<'a>) -> Option<&'a str> {
    dtb.root().chosen().stdout()?.params
}

pub fn diag_uart_range<'a>(
    dtb: &Fdt<'a>,
) -> Option<(PhysicalAddress, usize, bool, bool, Compatible<'a>)> {
    let uart_node = diag_uart_node(dtb)?;
    let skip_init = uart_node.raw_property("skip-init").is_some();
    let cts_event_walkaround = uart_node.raw_property("cts-event-walkaround").is_some();
    let compatible = uart_node.property::<Compatible>()?;

    let memory = uart_node.reg()?.iter::<usize, usize>().next()?.ok()?;
    let address = translate_mmio_address(dtb, &uart_node, &memory)?;

    Some((
        PhysicalAddress::new(address),
        memory.len,
        skip_init,
        cts_event_walkaround,
        compatible,
    ))
}

#[allow(unused)]
pub fn fill_env_data(dt: &Fdt, env_base: usize) -> usize {
    if let Some(bootargs) = dt.root().chosen().bootargs() {
        let bootargs_len = bootargs.len();

        let env_base_slice =
            unsafe { slice::from_raw_parts_mut(env_base as *mut u8, bootargs_len) };
        env_base_slice[..bootargs_len].clone_from_slice(bootargs.as_bytes());

        bootargs_len
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::{
        explicit_cell_sizes, translate_armv7_mmio_address_fallible, translate_mmio_address,
        translate_mmio_address_fallible, visit_fdt_memory_reservations,
        visit_fixed_reserved_memory_ranges, FallibleFdt, Fdt,
        FdtError,
    };

    #[cfg(dtb)]
    use super::decode_legacy_interrupt;

    #[repr(C, align(4))]
    #[derive(Copy, Clone)]
    struct AlignedDtb<const N: usize>([u8; N]);

    impl<const N: usize> AlignedDtb<N> {
        fn fdt(&self) -> Fdt<'_> {
            unsafe {
                Fdt::new(std::slice::from_raw_parts(
                    (&raw const self.0) as *const u32,
                    N.div_ceil(4), // FIXME this is UB, but necessary: https://github.com/repnop/fdt/issues/64
                ))
                .unwrap()
            }
        }

        fn fallible_fdt(&self) -> FallibleFdt<'_> {
            unsafe {
                let data = core::slice::from_raw_parts(
                    (&raw const self.0) as *const u32,
                    N.div_ceil(4), // Keep the same aligned fixture representation as fdt().
                );
                fdt::Fdt::new_fallible(data).unwrap()
            }
        }
    }

    static MMIO_DTB: &AlignedDtb<1190> = &AlignedDtb(*include_bytes!("testdata/mmio.dtb"));
    static INVALID_RESERVED_MEMORY_DTB: &AlignedDtb<302> =
        &AlignedDtb(*include_bytes!("testdata/invalid-reserved-memory.dtb"));

    // Build a small real FDT blob around a GICv2 node. Keeping the fixture
    // synthetic makes it possible to corrupt exact property byte lengths while
    // still exercising the production FallibleFdt helpers.
    fn append_be32(bytes: &mut Vec<u8>, value: u32) {
        bytes.extend_from_slice(&value.to_be_bytes());
    }

    fn align_fdt_block(bytes: &mut Vec<u8>) {
        while bytes.len() % 4 != 0 {
            bytes.push(0);
        }
    }

    fn append_node_start(structure: &mut Vec<u8>, name: &str) {
        append_be32(structure, 1); // FDT_BEGIN_NODE
        structure.extend_from_slice(name.as_bytes());
        structure.push(0);
        align_fdt_block(structure);
    }

    fn append_node_end(structure: &mut Vec<u8>) {
        append_be32(structure, 2); // FDT_END_NODE
    }

    fn append_property(
        structure: &mut Vec<u8>,
        strings: &mut Vec<u8>,
        name: &str,
        value: &[u8],
    ) {
        let mut nul_name = name.as_bytes().to_vec();
        nul_name.push(0);
        let name_offset = strings
            .windows(nul_name.len())
            .position(|candidate| candidate == nul_name)
            .map(|offset| offset as u32)
            .unwrap_or_else(|| {
                let offset = strings.len() as u32;
                strings.extend_from_slice(&nul_name);
                offset
            });

        append_be32(structure, 3); // FDT_PROP
        append_be32(structure, value.len() as u32);
        append_be32(structure, name_offset);
        structure.extend_from_slice(value);
        align_fdt_block(structure);
    }

    fn encode_cells(cells: &[u32]) -> Vec<u8> {
        cells.iter().flat_map(|cell| cell.to_be_bytes()).collect()
    }

    fn synthetic_gic_words(reg: &[u8], ranges: &[u8]) -> Vec<u32> {
        let mut structure = Vec::new();
        let mut strings = Vec::new();

        append_node_start(&mut structure, "");
        append_property(
            &mut structure,
            &mut strings,
            "#address-cells",
            &encode_cells(&[2]),
        );
        append_property(
            &mut structure,
            &mut strings,
            "#size-cells",
            &encode_cells(&[2]),
        );

        append_node_start(&mut structure, "soc");
        append_property(
            &mut structure,
            &mut strings,
            "#address-cells",
            &encode_cells(&[2]),
        );
        append_property(
            &mut structure,
            &mut strings,
            "#size-cells",
            &encode_cells(&[2]),
        );
        append_property(&mut structure, &mut strings, "ranges", ranges);

        append_node_start(&mut structure, "interrupt-controller@8000000");
        append_property(
            &mut structure,
            &mut strings,
            "compatible",
            b"arm,gic-400\\0",
        );
        append_property(
            &mut structure,
            &mut strings,
            "interrupt-controller",
            &[],
        );
        append_property(
            &mut structure,
            &mut strings,
            "#interrupt-cells",
            &encode_cells(&[3]),
        );
        append_property(&mut structure, &mut strings, "reg", reg);
        append_node_end(&mut structure); // GIC node
        append_node_end(&mut structure); // soc
        append_node_end(&mut structure); // root
        append_be32(&mut structure, 9); // FDT_END

        const HEADER_SIZE: usize = 40;
        const RESERVE_MAP_SIZE: usize = 16;
        let structure_offset = HEADER_SIZE + RESERVE_MAP_SIZE;
        let strings_offset = structure_offset + structure.len();
        let total_size = strings_offset + strings.len();

        let mut blob = Vec::with_capacity(total_size);
        for field in [
            0xD00D_FEED,
            total_size as u32,
            structure_offset as u32,
            strings_offset as u32,
            HEADER_SIZE as u32,
            17,
            16,
            0,
            strings.len() as u32,
            structure.len() as u32,
        ] {
            append_be32(&mut blob, field);
        }
        blob.extend_from_slice(&[0; RESERVE_MAP_SIZE]);
        blob.extend_from_slice(&structure);
        blob.extend_from_slice(&strings);

        blob.chunks(4)
            .map(|chunk| {
                let mut word = [0; 4];
                word[..chunk.len()].copy_from_slice(chunk);
                u32::from_ne_bytes(word)
            })
            .collect()
    }

    // Build an IRQ graph fixture independently of MMIO layout. Property bytes
    // are supplied verbatim so malformed phandles and interrupt records reach
    // the exact production graph decoder under test.
    #[cfg(dtb)]
    fn synthetic_irq_graph_words(
        controller_properties: &[(&str, &[u8])],
        inherited_properties: &[(&str, &[u8])],
        device_properties: &[(&str, &[u8])],
        duplicate_controller: bool,
    ) -> Vec<u32> {
        let mut structure = Vec::new();
        let mut strings = Vec::new();

        append_node_start(&mut structure, "");
        append_node_start(&mut structure, "soc");
        for (name, value) in inherited_properties {
            append_property(&mut structure, &mut strings, name, value);
        }

        let append_controller = |name: &str,
                                 structure: &mut Vec<u8>,
                                 strings: &mut Vec<u8>| {
            append_node_start(structure, name);
            append_property(structure, strings, "compatible", b"arm,gic-400\0");
            for (property, value) in controller_properties {
                append_property(structure, strings, property, value);
            }
            append_node_end(structure);
        };

        append_controller("interrupt-controller@0", &mut structure, &mut strings);
        if duplicate_controller {
            append_controller(
                "duplicate-interrupt-controller@1",
                &mut structure,
                &mut strings,
            );
        }

        append_node_start(&mut structure, "device@0");
        for (name, value) in device_properties {
            append_property(&mut structure, &mut strings, name, value);
        }
        append_node_end(&mut structure);
        append_node_end(&mut structure); // soc
        append_node_end(&mut structure); // root
        append_be32(&mut structure, 9); // FDT_END

        const HEADER_SIZE: usize = 40;
        const RESERVE_MAP_SIZE: usize = 16;
        let structure_offset = HEADER_SIZE + RESERVE_MAP_SIZE;
        let strings_offset = structure_offset + structure.len();
        let total_size = strings_offset + strings.len();

        let mut blob = Vec::with_capacity(total_size);
        for field in [
            0xD00D_FEED,
            total_size as u32,
            structure_offset as u32,
            strings_offset as u32,
            HEADER_SIZE as u32,
            17,
            16,
            0,
            strings.len() as u32,
            structure.len() as u32,
        ] {
            append_be32(&mut blob, field);
        }
        blob.extend_from_slice(&[0; RESERVE_MAP_SIZE]);
        blob.extend_from_slice(&structure);
        blob.extend_from_slice(&strings);

        blob.chunks(4)
            .map(|chunk| {
                let mut word = [0; 4];
                word[..chunk.len()].copy_from_slice(chunk);
                u32::from_ne_bytes(word)
            })
            .collect()
    }

    #[cfg(dtb)]
    fn synthetic_irq_specifier(
        controller_properties: &[(&str, &[u8])],
        inherited_properties: &[(&str, &[u8])],
        device_properties: &[(&str, &[u8])],
        duplicate_controller: bool,
    ) -> syscall::Result<(u32, super::IrqCell)> {
        let words = synthetic_irq_graph_words(
            controller_properties,
            inherited_properties,
            device_properties,
            duplicate_controller,
        );
        let fdt = fdt::Fdt::new_fallible(&words).expect("synthetic IRQ DTB header is valid");
        let node = fdt
            .find_node("/soc/device@0")
            .expect("synthetic IRQ device path is valid")
            .expect("synthetic IRQ device exists");
        let (parent, specifier) =
            super::irqchip::interrupt_specifier_fallible(&fdt, node, 0)?;
        Ok((parent.as_u32(), specifier))
    }

    #[cfg(dtb)]
    fn assert_synthetic_irq_rejected(
        controller_properties: &[(&str, &[u8])],
        inherited_properties: &[(&str, &[u8])],
        device_properties: &[(&str, &[u8])],
        duplicate_controller: bool,
    ) {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            synthetic_irq_specifier(
                controller_properties,
                inherited_properties,
                device_properties,
                duplicate_controller,
            )
        }));
        assert!(outcome.is_ok(), "malformed IRQ graph must return, not unwind");
        assert!(outcome.unwrap().is_err(), "malformed IRQ graph must be rejected");
    }

    fn synthetic_gic_reg() -> Vec<u8> {
        encode_cells(&[
            0, 0x0800_0000, 0, 0x0001_0000,
            0, 0x0801_0000, 0, 0x0001_0000,
        ])
    }

    fn synthetic_gic_ranges() -> Vec<u8> {
        encode_cells(&[
            0, 0x0800_0000,
            0, 0x0800_0000,
            0, 0x0010_0000,
        ])
    }

    fn translated(path: &str) -> Option<usize> {
        let fdt = MMIO_DTB.fdt();
        let node = fdt.find_node(path).unwrap();
        let region = node
            .reg()
            .unwrap()
            .iter::<usize, usize>()
            .next()
            .unwrap()
            .unwrap();
        translate_mmio_address(&fdt, &node, &region)
    }

    fn fallible_translated(path: &str) -> Result<Option<usize>, FdtError> {
        let fdt = MMIO_DTB.fallible_fdt();
        let node = fdt
            .find_node(path)?
            .ok_or(FdtError::MissingRequiredNode("MMIO test device"))?;
        let regions = node
            .reg()?
            .ok_or(FdtError::MissingRequiredNode("reg"))?;
        let region = regions
            .iter::<usize, usize>()
            .next()
            .ok_or(FdtError::InvalidPropertyValue)??;
        translate_mmio_address_fallible(&fdt, &node, &region)
    }

    #[test]
    fn decodes_the_first_two_register_regions_from_fallible_fdt() {
        use super::first_two_fallible_reg_entries;

        let fdt = MMIO_DTB.fallible_fdt();
        let node = fdt
            .find_node("/reserved-memory/buffers@3000")
            .unwrap()
            .unwrap();
        let (distributor, cpu_interface) =
            first_two_fallible_reg_entries(&node).unwrap();

        assert_eq!(distributor.address, 0x3000);
        assert_eq!(distributor.len, 0x80);
        assert_eq!(cpu_interface.address, 0x4000);
        assert_eq!(cpu_interface.len, 0x40);
    }

    #[test]
    fn rejects_missing_or_incomplete_fallible_reg_regions() {
        use super::first_two_fallible_reg_entries;

        let fdt = MMIO_DTB.fallible_fdt();

        let root = fdt.find_node("/").unwrap().unwrap();
        assert!(matches!(
            first_two_fallible_reg_entries(&root),
            Err(super::FdtError::InvalidPropertyValue)
        ));

        let single_region = fdt
            .find_node("/soc/bus@1000/serial@200")
            .unwrap()
            .unwrap();
        assert!(matches!(
            first_two_fallible_reg_entries(&single_region),
            Err(super::FdtError::InvalidPropertyValue)
        ));
    }

    #[test]
    fn synthetic_gic_fixture_decodes_and_translates_both_register_windows() {
        use super::first_two_fallible_reg_entries;

        let words = synthetic_gic_words(&synthetic_gic_reg(), &synthetic_gic_ranges());
        let fdt = fdt::Fdt::new_fallible(&words).unwrap();
        let node = fdt
            .find_node("/soc/interrupt-controller@8000000")
            .unwrap()
            .unwrap();
        let (distributor, cpu_interface) =
            first_two_fallible_reg_entries(&node).unwrap();

        assert_eq!(distributor.address, 0x0800_0000);
        assert_eq!(distributor.len, 0x1_0000);
        assert_eq!(cpu_interface.address, 0x0801_0000);
        assert_eq!(cpu_interface.len, 0x1_0000);
        assert_eq!(
            translate_mmio_address_fallible(&fdt, &node, &distributor).unwrap(),
            Some(0x0800_0000)
        );
        assert_eq!(
            translate_mmio_address_fallible(&fdt, &node, &cpu_interface).unwrap(),
            Some(0x0801_0000)
        );
    }

    #[test]
    fn synthetic_gic_fixture_checks_armv7_phys_offset_and_virtual_span() {
        use super::first_two_fallible_reg_entries;

        const ARMV7_PHYS_OFFSET: usize = 0x8000_0000;
        let translate_distributor = |parent_base: u32| -> Result<Option<usize>, FdtError> {
            let ranges = encode_cells(&[
                0, 0x0800_0000, // child-bus base
                0, parent_base, // physical parent-bus base
                0, 0x0001_0000, // complete 64 KiB GIC window
            ]);
            let words = synthetic_gic_words(&synthetic_gic_reg(), &ranges);
            let fdt = fdt::Fdt::new_fallible(&words)?;
            let node = fdt
                .find_node("/soc/interrupt-controller@8000000")?
                .ok_or(FdtError::MissingRequiredNode("synthetic GIC"))?;
            let (distributor, _) = first_two_fallible_reg_entries(&node)?;

            translate_armv7_mmio_address_fallible(
                &fdt,
                &node,
                &distributor,
                ARMV7_PHYS_OFFSET,
            )
        };

        // The final byte lands exactly at 0xFFFF_FFFF and remains valid.
        assert_eq!(translate_distributor(0x7FFF_0000).unwrap(), Some(0xFFFF_0000));

        // Adding PHYS_OFFSET to 0x8000_0000 exceeds the AArch32 address space.
        let base_overflow = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            translate_distributor(0x8000_0000)
        }));
        assert!(base_overflow.is_ok(), "PHYS_OFFSET overflow must return, not unwind");
        assert!(matches!(
            base_overflow.unwrap(),
            Err(FdtError::InvalidPropertyValue)
        ));

        // The base still fits, but the last byte of the 64 KiB window does not.
        let span_overflow = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            translate_distributor(0x7FFF_0001)
        }));
        assert!(span_overflow.is_ok(), "MMIO span overflow must return, not unwind");
        assert!(matches!(
            span_overflow.unwrap(),
            Err(FdtError::InvalidPropertyValue)
        ));
    }

    #[test]
    fn synthetic_gic_fixture_rejects_truncated_or_incomplete_reg_without_panicking() {
        use super::first_two_fallible_reg_entries;

        let valid_reg = synthetic_gic_reg();
        let malformed_regs = [
            valid_reg[..31].to_vec(), // two entries truncated by one byte
            valid_reg[..16].to_vec(), // only the distributor entry
            {
                let mut value = valid_reg.clone();
                value.push(0xAA); // an otherwise valid pair plus a partial cell
                value
            },
        ];

        for malformed_reg in malformed_regs {
            let words = synthetic_gic_words(&malformed_reg, &synthetic_gic_ranges());
            let fdt = fdt::Fdt::new_fallible(&words).unwrap();
            let node = fdt
                .find_node("/soc/interrupt-controller@8000000")
                .unwrap()
                .unwrap();

            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                first_two_fallible_reg_entries(&node)
            }));
            assert!(outcome.is_ok(), "malformed GIC reg must return, not unwind");
            assert!(matches!(
                outcome.unwrap(),
                Err(FdtError::InvalidPropertyValue)
            ));
        }
    }

    #[test]
    fn synthetic_gic_fixture_rejects_incomplete_ancestor_ranges_without_panicking() {
        use super::first_two_fallible_reg_entries;

        let mut malformed_ranges = synthetic_gic_ranges();
        malformed_ranges.extend_from_slice(&[0, 0, 0, 1]); // trailing partial entry
        let words = synthetic_gic_words(&synthetic_gic_reg(), &malformed_ranges);
        let fdt = fdt::Fdt::new_fallible(&words).unwrap();
        let node = fdt
            .find_node("/soc/interrupt-controller@8000000")
            .unwrap()
            .unwrap();
        let (distributor, _) = first_two_fallible_reg_entries(&node).unwrap();

        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            translate_mmio_address_fallible(&fdt, &node, &distributor)
        }));
        assert!(outcome.is_ok(), "malformed GIC ranges must return, not unwind");
        assert!(matches!(
            outcome.unwrap(),
            Err(FdtError::InvalidPropertyValue)
        ));
    }

    #[test]
    fn synthetic_gic_fixture_distinguishes_valid_non_covering_ranges() {
        use super::first_two_fallible_reg_entries;

        let non_covering_ranges = encode_cells(&[
            0, 0x0900_0000,
            0, 0x0900_0000,
            0, 0x0010_0000,
        ]);
        let words = synthetic_gic_words(&synthetic_gic_reg(), &non_covering_ranges);
        let fdt = fdt::Fdt::new_fallible(&words).unwrap();
        let node = fdt
            .find_node("/soc/interrupt-controller@8000000")
            .unwrap()
            .unwrap();
        let (distributor, _) = first_two_fallible_reg_entries(&node).unwrap();

        assert_eq!(
            translate_mmio_address_fallible(&fdt, &node, &distributor).unwrap(),
            None
        );
    }

    #[test]
    fn parses_complete_fdt_string_properties() {
        use super::fdt_string_equals;

        assert!(fdt_string_equals(b"hvc\0", b"hvc"));
        assert!(fdt_string_equals(b"smc\0", b"smc"));
        assert!(!fdt_string_equals(b"hvc", b"hvc"));
        assert!(!fdt_string_equals(b"hvc\0trailing", b"hvc"));
        assert!(!fdt_string_equals(b"invalid\0", b"hvc"));
    }

    #[test]
    fn parses_fdt_string_lists_and_rejects_malformed_lists() {
        use super::fdt_string_list_contains;

        let psci: &[&[u8]] = &[b"arm,psci-1.0", b"arm,psci-0.2"];
        assert_eq!(
            fdt_string_list_contains(b"vendor,platform\0arm,psci-1.0\0", psci),
            Some(true)
        );
        assert_eq!(
            fdt_string_list_contains(b"arm,psci-0.2\0", psci),
            Some(true)
        );
        assert_eq!(
            fdt_string_list_contains(b"vendor,platform\0", psci),
            Some(false)
        );
        assert_eq!(fdt_string_list_contains(b"arm,psci-1.0", psci), None);
        assert_eq!(fdt_string_list_contains(b"arm,psci-1.0\0\0", psci), None);
        assert_eq!(fdt_string_list_contains(b"\0", psci), None);
    }

    #[cfg(dtb)]
    #[test]
    fn fallible_irq_graph_decodes_inherited_and_extended_specifiers() {
        let phandle = encode_cells(&[1]);
        let interrupt_cells = encode_cells(&[3]);
        let marker: &[u8] = &[];
        let inherited_parent = encode_cells(&[1]);
        let legacy_interrupt = encode_cells(&[0, 37, 4]);
        let controller = [
            ("phandle", phandle.as_slice()),
            ("interrupt-controller", marker),
            ("#interrupt-cells", interrupt_cells.as_slice()),
        ];

        assert_eq!(
            synthetic_irq_specifier(
                &controller,
                &[("interrupt-parent", inherited_parent.as_slice())],
                &[("interrupts", legacy_interrupt.as_slice())],
                false,
            )
            .unwrap(),
            (1, super::IrqCell::L3(0, 37, 4))
        );

        // interrupts-extended has precedence and resolves its own provider,
        // independently of an inherited interrupt-parent property.
        let extended_interrupt = encode_cells(&[1, 0, 45, 8]);
        assert_eq!(
            synthetic_irq_specifier(
                &controller,
                &[],
                &[("interrupts-extended", extended_interrupt.as_slice())],
                false,
            )
            .unwrap(),
            (1, super::IrqCell::L3(0, 45, 8))
        );
    }

    #[cfg(dtb)]
    #[test]
    fn malformed_irq_graph_properties_return_errors_without_panicking() {
        let phandle = encode_cells(&[1]);
        let interrupt_cells = encode_cells(&[3]);
        let marker: &[u8] = &[];
        let inherited_parent = encode_cells(&[1]);
        let valid_interrupt = encode_cells(&[0, 37, 4]);
        let valid_controller = [
            ("phandle", phandle.as_slice()),
            ("interrupt-controller", marker),
            ("#interrupt-cells", interrupt_cells.as_slice()),
        ];

        // Truncated, reserved and unresolved inherited provider references.
        for bad_parent in [
            vec![0, 0, 1],
            encode_cells(&[0]),
            encode_cells(&[u32::MAX]),
            encode_cells(&[99]),
        ] {
            assert_synthetic_irq_rejected(
                &valid_controller,
                &[("interrupt-parent", bad_parent.as_slice())],
                &[("interrupts", valid_interrupt.as_slice())],
                false,
            );
        }

        // Missing, conflicting, duplicate and malformed controller phandles.
        assert_synthetic_irq_rejected(
            &[
                ("interrupt-controller", marker),
                ("#interrupt-cells", interrupt_cells.as_slice()),
            ],
            &[("interrupt-parent", inherited_parent.as_slice())],
            &[("interrupts", valid_interrupt.as_slice())],
            false,
        );
        let conflicting_legacy = encode_cells(&[2]);
        assert_synthetic_irq_rejected(
            &[
                ("phandle", phandle.as_slice()),
                ("linux,phandle", conflicting_legacy.as_slice()),
                ("interrupt-controller", marker),
                ("#interrupt-cells", interrupt_cells.as_slice()),
            ],
            &[("interrupt-parent", inherited_parent.as_slice())],
            &[("interrupts", valid_interrupt.as_slice())],
            false,
        );
        assert_synthetic_irq_rejected(
            &valid_controller,
            &[("interrupt-parent", inherited_parent.as_slice())],
            &[("interrupts", valid_interrupt.as_slice())],
            true,
        );

        // Malformed and unsupported #interrupt-cells encodings.
        for cell_property in [
            None,
            Some(Vec::new()),
            Some(encode_cells(&[0])),
            Some(encode_cells(&[4])),
            Some(vec![0, 0, 0]),
        ] {
            let mut controller = vec![
                ("phandle", phandle.as_slice()),
                ("interrupt-controller", marker),
            ];
            if let Some(value) = cell_property.as_ref() {
                controller.push(("#interrupt-cells", value.as_slice()));
            }
            assert_synthetic_irq_rejected(
                &controller,
                &[("interrupt-parent", inherited_parent.as_slice())],
                &[("interrupts", valid_interrupt.as_slice())],
                false,
            );
        }

        // The provider marker must be present and empty.
        assert_synthetic_irq_rejected(
            &[
                ("phandle", phandle.as_slice()),
                ("#interrupt-cells", interrupt_cells.as_slice()),
            ],
            &[("interrupt-parent", inherited_parent.as_slice())],
            &[("interrupts", valid_interrupt.as_slice())],
            false,
        );
        assert_synthetic_irq_rejected(
            &[
                ("phandle", phandle.as_slice()),
                ("interrupt-controller", &[1]),
                ("#interrupt-cells", interrupt_cells.as_slice()),
            ],
            &[("interrupt-parent", inherited_parent.as_slice())],
            &[("interrupts", valid_interrupt.as_slice())],
            false,
        );

        // Legacy and extended payloads reject partial cells and truncated
        // phandle/specifier records rather than silently ignoring a suffix.
        let mut partial_legacy = valid_interrupt.clone();
        partial_legacy.push(0xAA);
        assert_synthetic_irq_rejected(
            &valid_controller,
            &[("interrupt-parent", inherited_parent.as_slice())],
            &[("interrupts", partial_legacy.as_slice())],
            false,
        );
        for malformed_extended in [
            Vec::new(),
            vec![0, 0, 1],
            {
                let mut value = phandle.clone();
                value.extend_from_slice(&valid_interrupt[..11]);
                value
            },
            encode_cells(&[99, 0, 37, 4]),
        ] {
            assert_synthetic_irq_rejected(
                &valid_controller,
                &[],
                &[("interrupts-extended", malformed_extended.as_slice())],
                false,
            );
        }
    }

    #[cfg(dtb)]
    #[test]
    fn decodes_legacy_interrupt_specifiers_with_one_two_and_three_cells() {
        assert_eq!(
            decode_legacy_interrupt(&[0, 0, 0, 5], 1, 0),
            Some(super::IrqCell::L1(5))
        );
        assert_eq!(
            decode_legacy_interrupt(&[0, 0, 0, 5, 0, 0, 0, 4], 2, 0),
            Some(super::IrqCell::L2(5, 4))
        );
        assert_eq!(
            decode_legacy_interrupt(
                &[0, 0, 0, 0, 0, 0, 0, 9, 0, 0, 0, 4],
                3,
                0
            ),
            Some(super::IrqCell::L3(0, 9, 4))
        );
    }

    #[cfg(dtb)]
    #[test]
    fn rejects_unsupported_or_truncated_interrupt_specifiers() {
        assert_eq!(decode_legacy_interrupt(&[], 0, 0), None);
        assert_eq!(decode_legacy_interrupt(&[0; 16], 4, 0), None);
        assert_eq!(decode_legacy_interrupt(&[0; 5], 1, 0), None);
        assert_eq!(decode_legacy_interrupt(&[0; 4], 2, 0), None);
    }

    #[cfg(dtb)]
    #[test]
    fn rejects_interrupt_specifier_indices_outside_the_property() {
        assert_eq!(decode_legacy_interrupt(&[0, 0, 0, 5], 1, 1), None);
        assert_eq!(decode_legacy_interrupt(&[0; 8], 2, usize::MAX), None);
    }

    #[test]
    fn fallible_translation_matches_nested_and_empty_ranges() {
        assert_eq!(
            fallible_translated("/soc/bus@1000/serial@200").unwrap(),
            Some(0x1200)
        );
        assert_eq!(
            fallible_translated("/identity-bus/device@3000").unwrap(),
            Some(0x3000)
        );
    }

    #[test]
    fn fallible_translation_accepts_exact_range_end() {
        assert_eq!(
            fallible_translated("/soc/bus@1000/device@ff0").unwrap(),
            Some(0x1ff0)
        );
    }

    #[test]
    fn fallible_translation_rejects_crossing_range_end() {
        assert_eq!(
            fallible_translated("/soc/bus@1000/device@ff1").unwrap(),
            None
        );
    }

    #[test]
    fn fallible_translation_rejects_zero_length_regions() {
        let fdt = MMIO_DTB.fallible_fdt();
        let node = fdt
            .find_node("/soc/bus@1000/serial@200")
            .unwrap()
            .unwrap();
        let mut region = node
            .reg()
            .unwrap()
            .unwrap()
            .iter::<usize, usize>()
            .next()
            .unwrap()
            .unwrap();
        region.len = 0;

        assert!(matches!(
            translate_mmio_address_fallible(&fdt, &node, &region),
            Err(FdtError::InvalidPropertyValue)
        ));
    }

    #[test]
    fn fallible_translation_rejects_address_span_overflow() {
        let fdt = MMIO_DTB.fallible_fdt();
        let node = fdt
            .find_node("/soc/bus@1000/serial@200")
            .unwrap()
            .unwrap();
        let region = fdt::properties::reg::RegEntry {
            address: usize::MAX,
            len: 2,
        };

        assert!(matches!(
            translate_mmio_address_fallible(&fdt, &node, &region),
            Err(FdtError::InvalidPropertyValue)
        ));
    }

    #[test]
    fn translates_uart_through_nested_and_empty_ranges() {
        assert_eq!(translated("/soc/bus@1000/serial@200"), Some(0x1200));
    }

    #[test]
    fn accepts_region_ending_exactly_at_range_boundary() {
        assert_eq!(translated("/soc/bus@1000/device@ff0"), Some(0x1ff0));
    }

    #[test]
    fn rejects_region_crossing_range_boundary() {
        assert_eq!(translated("/soc/bus@1000/device@ff1"), None);
    }

    #[test]
    fn empty_ranges_is_identity_mapping() {
        assert_eq!(translated("/identity-bus/device@3000"), Some(0x3000));
    }

    #[test]
    fn visits_fdt_and_static_reserved_memory_ranges() {
        let fdt = MMIO_DTB.fdt();
        let mut ranges = Vec::new();

        visit_fixed_reserved_memory_ranges(&fdt, &MMIO_DTB.0, |address, size| {
            ranges.push((address, size))
        });

        assert_eq!(
            ranges,
            vec![
                (0x1000, 0x100),
                (0x2000, 0x100),
                (0x3000, 0x80),
                (0x4000, 0x40),
                (0x6000, 0x200),
            ]
        );
    }

    #[test]
    fn rejects_invalid_fdt_reservation_map_bounds() {
        const RESERVATION_MAP_OFFSET_FIELD: usize = 16;

        for offset in [0, u32::MAX.wrapping_sub(7)] {
            let mut data = *MMIO_DTB;
            data.0[RESERVATION_MAP_OFFSET_FIELD..RESERVATION_MAP_OFFSET_FIELD + 4]
                .copy_from_slice(&offset.to_be_bytes());
            let fdt = data.fdt();
            let mut ranges = Vec::new();

            visit_fdt_memory_reservations(&fdt, &data.0, &mut |address, size| {
                ranges.push((address, size));
            });

            assert!(ranges.is_empty());
        }
    }

    #[test]
    fn rejects_an_unterminated_fdt_reservation_map() {
        const STRUCTURE_BLOCK_OFFSET_FIELD: usize = 8;
        const RESERVATION_MAP_OFFSET_FIELD: usize = 16;

        let mut data = *MMIO_DTB;
        let off_mem_rsvmap = u32::from_be_bytes(
            data.0[RESERVATION_MAP_OFFSET_FIELD..RESERVATION_MAP_OFFSET_FIELD + 4]
                .try_into()
                .unwrap(),
        );
        // Point off_dt_struct one entry past off_mem_rsvmap, cutting the
        // reservation map off before its terminating {0, 0} entry.
        let truncated_structure_offset = off_mem_rsvmap + 16;
        data.0[STRUCTURE_BLOCK_OFFSET_FIELD..STRUCTURE_BLOCK_OFFSET_FIELD + 4]
            .copy_from_slice(&truncated_structure_offset.to_be_bytes());
        let fdt = data.fdt();
        let mut ranges = Vec::new();

        visit_fdt_memory_reservations(&fdt, &data.0, &mut |address, size| {
            ranges.push((address, size))
        });

        // The one real entry that fit before the truncation is still
        // reported; parsing stops instead of reading past the map.
        assert_eq!(ranges, vec![(0x1000, 0x100)]);
    }

    #[test]
    fn explicit_cell_sizes_is_none_when_properties_are_missing() {
        let fdt = MMIO_DTB.fdt();
        let node = fdt.find_node("/reserved-memory/firmware@2000").unwrap();

        assert!(explicit_cell_sizes(node).is_none());
    }

    #[test]
    fn ignores_reserved_memory_children_with_nonempty_ranges() {
        let fdt = INVALID_RESERVED_MEMORY_DTB.fdt();
        let mut ranges = Vec::new();

        visit_fixed_reserved_memory_ranges(
            &fdt,
            &INVALID_RESERVED_MEMORY_DTB.0,
            |address, size| ranges.push((address, size)),
        );

        assert_eq!(ranges, vec![(0x1000, 0x100)]);
    }
}
