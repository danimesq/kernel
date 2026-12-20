use super::{FallibleFdt, FallibleFdtNode, Fdt};
use crate::{
    arch::device::irqchip::new_irqchip, cpu_set::LogicalCpuId, scheme::irq::irq_trigger,
    sync::CleanLockToken,
};
use alloc::{boxed::Box, vec::Vec};
use fdt::properties::PHandle;
use syscall::{Error, Result, EINVAL};

pub trait InterruptHandler {
    fn irq_handler(&mut self, irq: u32, token: &mut CleanLockToken);
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub enum IrqCell {
    L1(u32),
    L2(u32, u32),
    L3(u32, u32, u32),
}

pub trait InterruptController: InterruptHandler {
    /// Legacy controller initialization hook retained for non-ARM backends.
    /// ARMv7 dispatches through `irq_init_fallible` instead.
    fn irq_init(
        &mut self,
        fdt_opt: Option<&Fdt>,
        irq_desc: &mut [IrqDesc; 1024],
        ic_idx: usize,
        irq_idx: &mut usize,
    ) -> Result<()>;

    /// Initialize a controller using the NoPanic parser contract.
    ///
    /// Backends must override this before they can participate in the ARMv7
    /// device-tree initialization path.
    fn irq_init_fallible(
        &mut self,
        _fdt_opt: Option<&FallibleFdt>,
        _irq_desc: &mut [IrqDesc; 1024],
        _ic_idx: usize,
        _irq_idx: &mut usize,
    ) -> Result<()> {
        Err(Error::new(EINVAL))
    }
    fn irq_ack(&mut self) -> u32;
    fn irq_eoi(&mut self, irq_num: u32);
    fn irq_enable(&mut self, irq_num: u32);
    #[allow(unused)]
    fn irq_disable(&mut self, irq_num: u32);
    /// Configure the interrupt trigger mode from the devicetree specifier
    /// before enabling the interrupt. Controllers without configurable
    /// trigger modes may keep the default implementation.
    fn irq_configure(&mut self, _irq_data: IrqCell) -> Result<()> {
        Ok(())
    }
    fn irq_xlate(&self, irq_data: IrqCell) -> Result<usize>;
    fn irq_to_virq(&self, hwirq: u32) -> Option<usize>;
}

pub struct IrqConnection {
    pub parent_phandle: PHandle,
    pub parent: usize, // parent idx in chiplist
    pub parent_interrupt: Option<IrqCell>,
}

pub struct IrqChipItem {
    pub phandle: PHandle,
    pub parents: Vec<IrqConnection>,
    pub children: Vec<usize>, // child idx in chiplist
    pub ic: Box<dyn InterruptController>,
}

pub struct IrqChipList {
    pub chips: Vec<IrqChipItem>,
}

pub struct IrqDescItem {
    pub idx: usize,
    pub ic_idx: usize,               //ic idx in irq chip list
    pub child_ic_idx: Option<usize>, //ic idx in irq chip list
    pub ic_irq: u32,                 //hwirq in ic
    pub used: bool,
}

pub struct IrqDesc {
    pub basic: IrqDescItem,
    pub handler: Option<Box<dyn InterruptHandler>>,
}

fn irq_graph_error(message: &str) -> Error {
    error!("invalid FDT IRQ controller graph: {}", message);
    Error::new(EINVAL)
}

fn collect_nodes<'a>(fdt: &FallibleFdt<'a>) -> Result<Vec<FallibleFdtNode<'a>>> {
    let iterator = fdt
        .all_nodes()
        .map_err(|_| irq_graph_error("malformed FDT node tree"))?;
    let mut nodes = Vec::new();

    for entry in iterator {
        let (_, node) =
            entry.map_err(|_| irq_graph_error("malformed FDT node tree"))?;
        nodes.push(node);
    }

    Ok(nodes)
}

fn raw_property<'a>(node: &FallibleFdtNode<'a>, name: &str) -> Result<Option<&'a [u8]>> {
    node.raw_property(name)
        .map(|property| property.map(|property| property.value))
        .map_err(|_| irq_graph_error("malformed property encoding"))
}

fn raw_u32_property(node: &FallibleFdtNode<'_>, name: &str) -> Result<Option<u32>> {
    let Some(value) = raw_property(node, name)? else {
        return Ok(None);
    };
    let bytes: [u8; 4] = value
        .try_into()
        .map_err(|_| irq_graph_error("32-bit FDT property has an invalid length"))?;
    Ok(Some(u32::from_be_bytes(bytes)))
}

fn node_phandle(node: &FallibleFdtNode<'_>) -> Result<Option<u32>> {
    let standard = raw_u32_property(node, "phandle")?;
    let legacy = raw_u32_property(node, "linux,phandle")?;
    match (standard, legacy) {
        (Some(a), Some(b)) if a != b => {
            Err(irq_graph_error("phandle and linux,phandle disagree"))
        }
        (Some(value), _) | (_, Some(value)) if value != 0 && value != u32::MAX => {
            Ok(Some(value))
        }
        (Some(_), _) | (_, Some(_)) => Err(irq_graph_error("reserved phandle value")),
        _ => Ok(None),
    }
}

fn resolve_phandle<'a>(
    nodes: &[FallibleFdtNode<'a>],
    phandle: u32,
) -> Result<FallibleFdtNode<'a>> {
    if phandle == 0 || phandle == u32::MAX {
        return Err(irq_graph_error("reserved interrupt phandle"));
    }

    let mut resolved = None;
    for candidate in nodes {
        if node_phandle(candidate)? == Some(phandle) {
            if resolved.is_some() {
                return Err(irq_graph_error("duplicate phandle in FDT"));
            }
            resolved = Some(*candidate);
        }
    }

    resolved.ok_or_else(|| irq_graph_error("interrupt phandle does not resolve"))
}

fn first_compatible<'a>(node: &FallibleFdtNode<'a>) -> Result<&'a str> {
    let value = raw_property(node, "compatible")?
        .ok_or_else(|| irq_graph_error("interrupt controller has no compatible property"))?;
    if value.last() != Some(&0) {
        return Err(irq_graph_error("unterminated compatible string list"));
    }
    let first = value
        .split(|byte| *byte == 0)
        .next()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| irq_graph_error("empty compatible string"))?;
    core::str::from_utf8(first).map_err(|_| irq_graph_error("compatible string is not UTF-8"))
}

fn require_interrupt_controller(node: &FallibleFdtNode<'_>) -> Result<()> {
    match raw_property(node, "interrupt-controller")? {
        Some(value) if value.is_empty() => Ok(()),
        Some(_) => Err(irq_graph_error("interrupt-controller marker is not empty")),
        None => Err(irq_graph_error("interrupt parent is not an interrupt controller")),
    }
}

fn interrupt_cells(node: &FallibleFdtNode<'_>) -> Result<usize> {
    let cells = raw_u32_property(node, "#interrupt-cells")?
        .ok_or_else(|| irq_graph_error("interrupt controller has no valid #interrupt-cells"))?;
    let cells =
        usize::try_from(cells).map_err(|_| irq_graph_error("#interrupt-cells does not fit usize"))?;
    if !(1..=3).contains(&cells) {
        return Err(irq_graph_error("only 1, 2, or 3 interrupt cells are supported"));
    }
    Ok(cells)
}

fn inherited_interrupt_parent<'a>(
    nodes: &[FallibleFdtNode<'a>],
    node: FallibleFdtNode<'a>,
) -> Result<FallibleFdtNode<'a>> {
    let mut candidate = Some(node);
    while let Some(current) = candidate {
        if let Some(value) = raw_property(&current, "interrupt-parent")? {
            let bytes: [u8; 4] = value
                .try_into()
                .map_err(|_| irq_graph_error("interrupt-parent must contain one cell"))?;
            return resolve_phandle(nodes, u32::from_be_bytes(bytes));
        }
        candidate = current.parent();
    }

    node.parent()
        .ok_or_else(|| irq_graph_error("interrupt has no parent controller"))
}

/// Resolve one interrupt specifier from a device node using the same
/// FallibleFdt graph rules used during controller discovery.
pub(crate) fn interrupt_specifier_fallible<'a>(
    fdt: &FallibleFdt<'a>,
    node: FallibleFdtNode<'a>,
    index: usize,
) -> Result<(PHandle, IrqCell)> {
    let nodes = collect_nodes(fdt)?;
    let connections = parse_controller_connections(&nodes, node)?;
    let connection = connections
        .get(index)
        .ok_or_else(|| irq_graph_error("requested interrupt specifier is absent"))?;
    let specifier = connection
        .parent_interrupt
        .ok_or_else(|| irq_graph_error("interrupt specifier has no decodable address"))?;
    Ok((connection.parent_phandle, specifier))
}

fn gate_interrupt_address(addr: IrqCell) -> Option<IrqCell> {
    match addr {
        IrqCell::L1(u32::MAX) | IrqCell::L2(u32::MAX, _) | IrqCell::L3(u32::MAX, _, _) => None,
        _ => Some(addr),
    }
}

fn decode_irq_specifier(bytes: &[u8], cells: usize) -> Result<IrqCell> {
    crate::dtb::decode_legacy_interrupt(bytes, cells, 0)
        .ok_or_else(|| irq_graph_error("truncated or malformed interrupt specifier"))
}

fn parse_controller_connections<'a>(
    nodes: &[FallibleFdtNode<'a>],
    node: FallibleFdtNode<'a>,
) -> Result<Vec<IrqConnection>> {
    let mut connections = Vec::new();

    // interrupts-extended takes precedence and carries a phandle before each
    // variable-length specifier. Resolve every provider independently.
    if let Some(bytes) = raw_property(&node, "interrupts-extended")? {
        if bytes.is_empty() {
            return Err(irq_graph_error("empty interrupts-extended property"));
        }

        let mut offset = 0usize;
        while offset < bytes.len() {
            let phandle_end = offset
                .checked_add(core::mem::size_of::<u32>())
                .ok_or_else(|| irq_graph_error("interrupts-extended offset overflow"))?;
            let phandle_bytes = bytes
                .get(offset..phandle_end)
                .ok_or_else(|| irq_graph_error("truncated interrupts-extended phandle"))?;
            let phandle = u32::from_be_bytes(
                phandle_bytes
                    .try_into()
                    .map_err(|_| irq_graph_error("invalid interrupts-extended phandle"))?,
            );
            offset = phandle_end;

            let parent = resolve_phandle(nodes, phandle)?;
            require_interrupt_controller(&parent)?;
            let cells = interrupt_cells(&parent)?;
            let specifier_size = cells
                .checked_mul(core::mem::size_of::<u32>())
                .ok_or_else(|| irq_graph_error("interrupt specifier size overflow"))?;
            let specifier_end = offset
                .checked_add(specifier_size)
                .ok_or_else(|| irq_graph_error("interrupts-extended offset overflow"))?;
            let specifier = bytes
                .get(offset..specifier_end)
                .ok_or_else(|| irq_graph_error("truncated interrupts-extended specifier"))?;
            let parent_interrupt = decode_irq_specifier(specifier, cells)?;

            connections.push(IrqConnection {
                parent_phandle: PHandle::new(phandle),
                parent: 0,
                parent_interrupt: gate_interrupt_address(parent_interrupt),
            });
            offset = specifier_end;
        }

        return Ok(connections);
    }

    let Some(bytes) = raw_property(&node, "interrupts")? else {
        return Ok(connections);
    };
    if bytes.is_empty() {
        return Ok(connections);
    }

    let parent = inherited_interrupt_parent(nodes, node)?;
    require_interrupt_controller(&parent)?;
    let parent_phandle = node_phandle(&parent)?
        .ok_or_else(|| irq_graph_error("interrupt parent has no valid phandle"))?;
    let cells = interrupt_cells(&parent)?;
    let specifier_size = cells
        .checked_mul(core::mem::size_of::<u32>())
        .ok_or_else(|| irq_graph_error("interrupt specifier size overflow"))?;
    if bytes.len() % specifier_size != 0 {
        return Err(irq_graph_error("legacy interrupts property has a truncated specifier"));
    }

    for index in 0..(bytes.len() / specifier_size) {
        let start = index
            .checked_mul(specifier_size)
            .ok_or_else(|| irq_graph_error("legacy interrupt offset overflow"))?;
        let end = start
            .checked_add(specifier_size)
            .ok_or_else(|| irq_graph_error("legacy interrupt offset overflow"))?;
        let specifier = bytes
            .get(start..end)
            .ok_or_else(|| irq_graph_error("legacy interrupt specifier is out of bounds"))?;
        let parent_interrupt = decode_irq_specifier(specifier, cells)?;
        connections.push(IrqConnection {
            parent_phandle: PHandle::new(parent_phandle),
            parent: 0,
            parent_interrupt: gate_interrupt_address(parent_interrupt),
        });
    }

    Ok(connections)
}

// Build a deterministic parent-before-child order. Each child is released only
// after all of its distinct parent controllers have been initialized.
fn topological_order(parent_indices: &[Vec<usize>]) -> Option<Vec<usize>> {
    let count = parent_indices.len();
    let mut indegree = Vec::with_capacity(count);
    let mut children: Vec<Vec<usize>> = (0..count).map(|_| Vec::new()).collect();

    for (child, parents) in parent_indices.iter().enumerate() {
        let mut unique_parents = Vec::new();
        for &parent in parents {
            if parent >= count || parent == child {
                return None;
            }
            if !unique_parents.contains(&parent) {
                unique_parents.push(parent);
                children.get_mut(parent)?.push(child);
            }
        }
        indegree.push(unique_parents.len());
    }

    let mut queue = Vec::new();
    for (index, degree) in indegree.iter().enumerate() {
        if *degree == 0 {
            queue.push(index);
        }
    }

    let mut order = Vec::with_capacity(count);
    let mut cursor = 0usize;
    while cursor < queue.len() {
        let current = queue[cursor];
        order.push(current);
        let current_children = children.get(current)?;
        for &child in current_children {
            let degree = indegree.get_mut(child)?;
            *degree = degree.checked_sub(1)?;
            if *degree == 0 {
                queue.push(child);
            }
        }
        cursor += 1;
    }

    (order.len() == count).then_some(order)
}

impl IrqChipList {
    fn init_inner1(&mut self, fdt: &FallibleFdt) -> Result<()> {
        self.chips.clear();
        let nodes = collect_nodes(fdt)?;

        for node in nodes.iter().copied() {
            let Some(marker) = raw_property(&node, "interrupt-controller")? else {
                continue;
            };
            if !marker.is_empty() {
                return Err(irq_graph_error("interrupt-controller marker must be empty"));
            }

            let compatible = first_compatible(&node)?;
            let phandle = node_phandle(&node)?
                .ok_or_else(|| irq_graph_error("interrupt controller has a missing or invalid phandle"))?;
            if self
                .chips
                .iter()
                .any(|chip| chip.phandle.as_u32() == phandle)
            {
                return Err(irq_graph_error("duplicate interrupt-controller phandle"));
            }

            // Validate this even for root controllers. A malformed interrupt
            // domain must not be allowed to participate in later translation.
            let _ = interrupt_cells(&node)?;
            let parents = parse_controller_connections(&nodes, node)?;
            let ic = new_irqchip(compatible)
                .ok_or_else(|| irq_graph_error("no interrupt-controller implementation"))?;

            self.chips.push(IrqChipItem {
                phandle: PHandle::new(phandle),
                parents,
                children: Vec::new(),
                ic,
            });
        }

        Ok(())
    }

    fn init_inner2(&mut self) -> Result<Vec<usize>> {
        let count = self.chips.len();

        // Resolve phandles in a read-only pass, then write indices in a
        // separate pass. This keeps the vector borrows disjoint and explicit.
        let mut resolved_parents = Vec::new();
        for child_index in 0..count {
            for (connection_index, connection) in self.chips[child_index].parents.iter().enumerate() {
                let parent_phandle = connection.parent_phandle;
                let parent_index = self
                    .chips
                    .iter()
                    .position(|chip| chip.phandle == parent_phandle)
                    .ok_or_else(|| irq_graph_error("interrupt parent phandle has no controller node"))?;
                if parent_index == child_index {
                    return Err(irq_graph_error("interrupt controller cannot parent itself"));
                }
                resolved_parents.push((child_index, connection_index, parent_index));
            }
        }
        for (child_index, connection_index, parent_index) in resolved_parents {
            let connection = self
                .chips
                .get_mut(child_index)
                .and_then(|chip| chip.parents.get_mut(connection_index))
                .ok_or_else(|| irq_graph_error("resolved IRQ connection index is out of range"))?;
            connection.parent = parent_index;
        }

        let mut parent_indices = Vec::with_capacity(count);
        for child_index in 0..count {
            let mut unique_parents = Vec::new();
            for connection in &self.chips[child_index].parents {
                if !unique_parents.contains(&connection.parent) {
                    unique_parents.push(connection.parent);
                }
            }
            parent_indices.push(unique_parents);
        }

        let order = topological_order(&parent_indices)
            .ok_or_else(|| irq_graph_error("interrupt controller graph contains a cycle or invalid edge"))?;

        for (child_index, parents) in parent_indices.iter().enumerate() {
            for &parent_index in parents {
                let parent = self
                    .chips
                    .get_mut(parent_index)
                    .ok_or_else(|| irq_graph_error("interrupt graph parent index is out of range"))?;
                if !parent.children.contains(&child_index) {
                    parent.children.push(child_index);
                }
            }
        }

        Ok(order)
    }

    fn init_inner3(
        &mut self,
        fdt_opt: Option<&Fdt>,
        fallible_fdt_opt: Option<&FallibleFdt>,
        irq_desc: &mut [IrqDesc; 1024],
        order: Vec<usize>,
    ) -> Result<()> {
        let mut irq_idx = 0usize;

        for current_index in order {
            let parent_connections = {
                let current = self
                    .chips
                    .get_mut(current_index)
                    .ok_or_else(|| irq_graph_error("topological IRQ order contains an invalid index"))?;

                #[cfg(target_arch = "arm")]
                current
                    .ic
                    .irq_init_fallible(fallible_fdt_opt, irq_desc, current_index, &mut irq_idx)
                    .map_err(|_| irq_graph_error("fallible interrupt controller initialization failed"))?;

                #[cfg(not(target_arch = "arm"))]
                current
                    .ic
                    .irq_init(fdt_opt, irq_desc, current_index, &mut irq_idx)
                    .map_err(|_| irq_graph_error("interrupt controller initialization failed"))?;

                current
                    .parents
                    .iter()
                    .filter_map(|connection| {
                        connection
                            .parent_interrupt
                            .map(|interrupt| (connection.parent, interrupt))
                    })
                    .collect::<Vec<_>>()
            };

            for (parent_index, parent_interrupt) in parent_connections {
                let virq = self
                    .chips
                    .get(parent_index)
                    .ok_or_else(|| irq_graph_error("resolved parent index is out of range"))?
                    .ic
                    .irq_xlate(parent_interrupt)
                    .map_err(|_| irq_graph_error("parent controller rejected child interrupt specifier"))?;
                let descriptor = irq_desc
                    .get_mut(virq)
                    .ok_or_else(|| irq_graph_error("translated virtual IRQ exceeds descriptor table"))?;
                descriptor.basic.child_ic_idx = Some(current_index);
            }
        }

        Ok(())
    }
}

pub struct IrqChipCore {
    //TODO: support multi level interrupt constrollers
    pub irq_chip_list: IrqChipList,
    pub irq_desc: [IrqDesc; 1024],
}

impl IrqChipCore {
    /// Return a controller only when its index is within the initialized list.
    fn controller_mut(&mut self, ic_idx: usize) -> Option<&mut IrqChipItem> {
        self.irq_chip_list.chips.get_mut(ic_idx)
    }

    /// Acknowledge an interrupt only when both the virtual descriptor and its
    /// owning controller are present. Invalid internal indices are rejected
    /// instead of becoming an out-of-bounds panic in interrupt context.
    pub fn irq_eoi(&mut self, virq: u32) -> bool {
        let Some((ic_idx, hwirq)) = self
            .irq_desc
            .get(virq as usize)
            .map(|desc| (desc.basic.ic_idx, desc.basic.ic_irq))
        else {
            return false;
        };

        let Some(controller) = self.controller_mut(ic_idx) else {
            return false;
        };
        controller.ic.irq_eoi(hwirq);
        true
    }

    pub fn irq_enable(&mut self, virq: u32) -> bool {
        let Some((ic_idx, hwirq)) = self
            .irq_desc
            .get(virq as usize)
            .map(|desc| (desc.basic.ic_idx, desc.basic.ic_irq))
        else {
            return false;
        };

        let Some(controller) = self.controller_mut(ic_idx) else {
            return false;
        };
        controller.ic.irq_enable(hwirq);
        true
    }

    #[allow(unused)]
    pub fn irq_disable(&mut self, virq: u32) -> bool {
        let Some((ic_idx, hwirq)) = self
            .irq_desc
            .get(virq as usize)
            .map(|desc| (desc.basic.ic_idx, desc.basic.ic_irq))
        else {
            return false;
        };

        let Some(controller) = self.controller_mut(ic_idx) else {
            return false;
        };
        controller.ic.irq_disable(hwirq);
        true
    }

    #[cfg(target_arch = "riscv64")]
    pub fn irq_to_virq(&self, ic_idx: usize, hwirq: u32) -> Option<usize> {
        self.irq_chip_list
            .chips
            .get(ic_idx)?
            .ic
            .irq_to_virq(hwirq)
    }

    pub fn irq_xlate(&self, ic_idx: usize, irq_data: &[u32]) -> Result<usize, Error> {
        let irq_data = match irq_data.len() {
            1 => IrqCell::L1(irq_data[0]),
            2 => IrqCell::L2(irq_data[0], irq_data[1]),
            3 => IrqCell::L3(irq_data[0], irq_data[1], irq_data[2]),
            _ => return Err(Error::new(EINVAL)),
        };
        self.irq_chip_list
            .chips
            .get(ic_idx)
            .ok_or_else(|| Error::new(EINVAL))?
            .ic
            .irq_xlate(irq_data)
    }

    pub fn trigger_virq(&mut self, virq: u32, token: &mut CleanLockToken) -> bool {
        let Some(desc) = self.irq_desc.get_mut(virq as usize) else {
            return false;
        };

        if let Some(handler) = desc.handler.as_mut() {
            handler.irq_handler(virq, token);
            return true;
        }

        let child_ic_idx = desc.basic.child_ic_idx;
        if let Some(ic_idx) = child_ic_idx {
            let Some(controller) = self.controller_mut(ic_idx) else {
                return false;
            };
            controller.ic.irq_handler(virq, token);
        } else {
            irq_trigger(virq as u8, token);
        }
        true
    }

    pub fn init(&mut self, fdt_opt: Option<&Fdt>) -> Result<()> {
        for (i, desc) in self.irq_desc.iter_mut().enumerate() {
            desc.basic.idx = i;
        }

        // Keep one NoPanic view of the immutable boot DTB for graph discovery
        // and every ARMv7 controller backend. The legacy view is retained only
        // for non-ARM architectures until their backends are migrated.
        let fallible_fdt = if fdt_opt.is_some() {
            Some(
                crate::dtb::fallible_global_dtb()
                    .ok_or_else(|| irq_graph_error("global FDT is unavailable"))?
                    .map_err(|_| irq_graph_error("global FDT header is malformed"))?,
            )
        } else {
            None
        };

        if let Some(fdt) = fallible_fdt.as_ref() {
            self.irq_chip_list.init_inner1(fdt)?;
        }

        let order = self.irq_chip_list.init_inner2()?;
        self.irq_chip_list
            .init_inner3(fdt_opt, fallible_fdt.as_ref(), &mut self.irq_desc, order)
    }

    pub fn phandle_to_ic_idx(&self, phandle: PHandle) -> Option<usize> {
        self.irq_chip_list
            .chips
            .iter()
            .position(|x| x.phandle == phandle)
    }

    pub fn irq_iter_for(&self, ic_idx: u32) -> impl Iterator<Item = u8> + '_ {
        self.irq_desc.iter().filter_map(move |x| {
            if x.basic.ic_idx == ic_idx as usize {
                Some(x.basic.ic_irq as u8)
            } else {
                None
            }
        })
    }
}

pub unsafe fn acknowledge(irq: usize) {
    if let Ok(virq) = u32::try_from(irq) {
        unsafe {
            let _ = IRQ_CHIP.irq_eoi(virq);
        }
    }
}

const INIT_HANDLER: Option<Box<dyn InterruptHandler>> = None;
const INIT_IRQ_DESC: IrqDesc = IrqDesc {
    basic: IrqDescItem {
        idx: 0,
        ic_idx: 0,
        ic_irq: 0,
        child_ic_idx: None,
        used: false,
    },
    handler: INIT_HANDLER,
};
pub static mut IRQ_CHIP: IrqChipCore = IrqChipCore {
    irq_chip_list: IrqChipList { chips: Vec::new() },
    irq_desc: [INIT_IRQ_DESC; 1024],
};

pub fn init(fdt: &Fdt) {
    let result = unsafe { IRQ_CHIP.init(Some(fdt)) };
    if let Err(error) = result {
        // Keep a stable serial marker for the production malformed-DTB QEMU
        // gate. This is emitted only after the fallible controller path has
        // returned an error, before normal logging or later device setup.
        #[cfg(target_arch = "arm")]
        crate::arch::armv7::debug::early_marker(b"FDT IRQ CONTROLLER INIT REJECTED");
        error!("FDT IRQ controller initialization was rejected: {:?}", error);
    }
}

pub fn register_irq(virq: u32, handler: Box<dyn InterruptHandler>) {
    unsafe {
        let Some(desc) = IRQ_CHIP.irq_desc.get_mut(virq as usize) else {
            error!("irq {} exceeds the descriptor table", virq);
            return;
        };
        if desc.handler.is_some() {
            error!("irq {} has already been registered!", virq);
            return;
        }

        desc.handler = Some(handler);
    }
}

#[inline]
pub fn is_reserved(_cpu_id: LogicalCpuId, index: u8) -> bool {
    unsafe {
        IRQ_CHIP
            .irq_desc
            .get(index as usize)
            .is_some_and(|desc| desc.basic.used)
    }
}

#[inline]
pub fn set_reserved(_cpu_id: LogicalCpuId, index: u8, reserved: bool) {
    unsafe {
        let Some(desc) = IRQ_CHIP.irq_desc.get_mut(index as usize) else {
            return;
        };
        desc.basic.used = reserved;
        if reserved {
            let _ = IRQ_CHIP.irq_enable(index as u32);
        } else {
            let _ = IRQ_CHIP.irq_disable(index as u32);
        }
    }
}

pub fn available_irqs_iter(_cpu_id: LogicalCpuId) -> impl Iterator<Item = u8> + 'static {
    error!("available_irqs_iter has been called");
    0..0
}

#[cfg(test)]
mod tests {
    use super::topological_order;

    #[test]
    fn parents_are_initialized_before_their_children() {
        let parents = alloc::vec![alloc::vec![], alloc::vec![0], alloc::vec![1], alloc::vec![2]];
        assert_eq!(topological_order(&parents), Some(alloc::vec![0, 1, 2, 3]));
    }

    #[test]
    fn child_waits_for_all_distinct_parents() {
        let parents = alloc::vec![alloc::vec![], alloc::vec![], alloc::vec![0, 1], alloc::vec![2]];
        assert_eq!(topological_order(&parents), Some(alloc::vec![0, 1, 2, 3]));
    }

    #[test]
    fn repeated_interrupts_from_one_parent_create_one_graph_edge() {
        let parents = alloc::vec![alloc::vec![], alloc::vec![0, 0], alloc::vec![1]];
        assert_eq!(topological_order(&parents), Some(alloc::vec![0, 1, 2]));
    }

    #[test]
    fn rejects_parent_indices_outside_the_graph() {
        let parents = alloc::vec![alloc::vec![2], alloc::vec![]];
        assert_eq!(topological_order(&parents), None);
    }

    #[test]
    fn rejects_self_parent_edges() {
        let parents = alloc::vec![alloc::vec![0]];
        assert_eq!(topological_order(&parents), None);
    }

    #[test]
    fn rejects_cycles() {
        let parents = alloc::vec![alloc::vec![1], alloc::vec![0]];
        assert_eq!(topological_order(&parents), None);
    }

    #[test]
    fn runtime_irq_operations_reject_missing_or_invalid_controller_indices() {
        let mut core = super::IrqChipCore {
            irq_chip_list: super::IrqChipList {
                chips: alloc::vec::Vec::new(),
            },
            irq_desc: [super::INIT_IRQ_DESC; 1024],
        };

        // Descriptor zero exists, but its default controller index has no
        // corresponding controller in the empty list.
        assert!(!core.irq_eoi(0));
        assert!(!core.irq_enable(0));
        assert!(!core.irq_disable(0));

        // An invalid virtual IRQ must be rejected before reading the table.
        assert!(!core.irq_eoi(u32::MAX));
        assert!(!core.irq_enable(u32::MAX));
        assert!(!core.irq_disable(u32::MAX));

        // A malformed child-controller index is rejected by the same
        // checked lookup used by interrupt dispatch.
        assert!(core.controller_mut(usize::MAX).is_none());
    }
}

