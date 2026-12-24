use super::{FallibleFdt, FallibleFdtNode, Fdt};
#[cfg(dtb)]
use crate::arch::device::irqchip::new_irqchip;
use crate::{cpu_set::LogicalCpuId, scheme::irq::irq_trigger, sync::CleanLockToken};
use alloc::{boxed::Box, vec::Vec};
use fdt::properties::PHandle;
use syscall::{Error, Result, EINVAL};

/// Optional acknowledgement requested by a leaf handler.
///
/// The IRQ core performs the controller EOI only after the handler borrow has
/// ended. This is required by cascaded controllers such as R_INTC, whose local
/// latch ACK must not recursively borrow the global IRQ chip from IRQ context.
pub struct IrqAck {
    requested: bool,
}

impl IrqAck {
    pub const fn new() -> Self {
        Self { requested: false }
    }

    pub fn acknowledge(&mut self) {
        self.requested = true;
    }
}

pub trait InterruptHandler {
    fn irq_handler(&mut self, irq: u32, token: &mut CleanLockToken);

    fn irq_handler_with_ack(
        &mut self,
        irq: u32,
        token: &mut CleanLockToken,
        _ack: &mut IrqAck,
    ) {
        self.irq_handler(irq, token);
    }
}

/// Maximum number of virtual IRQs dispatched from one acknowledged root IRQ.
///
/// The queue is stack-local and allocation-free because interrupt dispatch must
/// not depend on the kernel heap being available or re-entrant.
pub const IRQ_DISPATCH_CAPACITY: usize = 128;

/// FIFO of virtual IRQs generated while draining one interrupt cascade.
pub struct IrqDispatch {
    pending: [u32; IRQ_DISPATCH_CAPACITY],
    next_read: usize,
    next_write: usize,
}

impl IrqDispatch {
    pub const fn new() -> Self {
        Self {
            pending: [0; IRQ_DISPATCH_CAPACITY],
            next_read: 0,
            next_write: 0,
        }
    }

    /// Append a valid virtual IRQ. Returns false for invalid IDs or overflow.
    pub fn enqueue(&mut self, virq: u32) -> bool {
        if virq >= 1024 || self.next_write >= IRQ_DISPATCH_CAPACITY {
            return false;
        }

        self.pending[self.next_write] = virq;
        self.next_write += 1;
        true
    }

    fn next(&mut self) -> Option<u32> {
        if self.next_read >= self.next_write {
            return None;
        }

        let virq = self.pending[self.next_read];
        self.next_read += 1;
        Some(virq)
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub enum IrqCell {
    L1(u32),
    L2(u32, u32),
    L3(u32, u32, u32),
}

fn parse_irq_cell(irq_data: &[u32]) -> Result<IrqCell, Error> {
    match irq_data.len() {
        1 => Ok(IrqCell::L1(irq_data[0])),
        2 => Ok(IrqCell::L2(irq_data[0], irq_data[1])),
        3 => Ok(IrqCell::L3(irq_data[0], irq_data[1], irq_data[2])),
        _ => Err(Error::new(EINVAL)),
    }
}

pub trait InterruptController: InterruptHandler {
    fn irq_init(
        &mut self,
        fdt_opt: Option<&Fdt>,
        irq_desc: &mut [IrqDesc; 1024],
        ic_idx: usize,
        irq_idx: &mut usize,
    ) -> Result<()>;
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

    /// Handle a cascaded interrupt without recursively borrowing IRQ_CHIP.
    ///
    /// Simple/root controllers can keep the legacy handler. Cascaded
    /// controllers should override this method and enqueue child virtual IRQs;
    /// the core drains those targets after the controller borrow has ended.
    fn irq_handler_with_dispatch(
        &mut self,
        irq: u32,
        token: &mut CleanLockToken,
        _dispatch: &mut IrqDispatch,
    ) {
        self.irq_handler(irq, token);
    }

    /// Notify a controller that one of its parent specifiers was attached
    /// to a concrete parent VIRQ. Multi-line cascades use this to associate
    /// each physical parent input with the correct local bank.
    fn irq_parent_connected(&mut self, _parent_interrupt: IrqCell, _parent_virq: usize) {}
}

/// The host test build exercises FDT graph parsing without an architecture
/// interrupt-controller backend. Production builds use the target-specific
/// factory imported above.
#[cfg(all(test, not(dtb)))]
fn new_irqchip(_compatible: &str) -> Option<Box<dyn InterruptController>> {
    None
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
    pub ic_idx: usize,                 // ic idx in irq chip list
    pub child_ic_indices: Vec<usize>,  // all child controllers attached to this VIRQ
    pub ic_irq: u32,                   // hwirq in ic
    pub used: bool,
}

impl IrqDescItem {
    fn add_child_controller(&mut self, child_ic_idx: usize) {
        if !self.child_ic_indices.contains(&child_ic_idx) {
            self.child_ic_indices.push(child_ic_idx);
        }
    }
}

pub struct IrqDesc {
    pub basic: IrqDescItem,
    pub handler: Option<Box<dyn InterruptHandler>>,
}

fn irq_graph_error(message: &str) -> Error {
    error!("invalid FDT IRQ controller graph: {}", message);
    Error::new(EINVAL)
}

fn collect_nodes<'a>(fdt: &FallibleFdt<'a>) -> Result<Vec<(usize, FallibleFdtNode<'a>)>> {
    let root = fdt
        .find_node("/")
        .map_err(|_| irq_graph_error("malformed FDT root node"))?
        .ok_or_else(|| irq_graph_error("FDT root node is missing"))?;
    let iterator = fdt
        .all_nodes()
        .map_err(|_| irq_graph_error("malformed FDT node tree"))?;
    let mut nodes = Vec::new();

    // The pinned fdt crate's all_nodes() walks descendants but omits "/".
    // Insert the root at depth zero so inherited properties declared there
    // participate in the same ancestor-resolution algorithm as every other
    // node. Node::parent() is only a one-level view and is not sufficient.
    nodes.push((0, root));

    for entry in iterator {
        let (depth, node) =
            entry.map_err(|_| irq_graph_error("malformed FDT node tree"))?;
        nodes.push((depth, node));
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
    nodes: &[(usize, FallibleFdtNode<'a>)],
    phandle: u32,
) -> Result<FallibleFdtNode<'a>> {
    if phandle == 0 || phandle == u32::MAX {
        return Err(irq_graph_error("reserved interrupt phandle"));
    }

    let mut resolved = None;
    for (_, candidate) in nodes {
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
    let name = node.name().map(|value| value.name).unwrap_or("<invalid-node-name>");
    let compatible = first_compatible(node).unwrap_or("<missing-or-invalid-compatible>");
    let phandle = node_phandle(node).unwrap_or(None).unwrap_or(u32::MAX);
    match raw_property(node, "interrupt-controller")? {
        Some(value) if value.is_empty() => Ok(()),
        Some(value) => {
            error!(
                "FDT IRQ parent candidate rejected: node={}, compatible={}, phandle={:#010x}, marker_len={}",
                name, compatible, phandle, value.len()
            );
            Err(irq_graph_error("interrupt-controller marker is not empty"))
        }
        None => {
            error!(
                "FDT IRQ parent candidate rejected: node={}, compatible={}, phandle={:#010x}, missing interrupt-controller marker",
                name, compatible, phandle
            );
            Err(irq_graph_error("interrupt parent is not an interrupt controller"))
        }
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
    nodes: &[(usize, FallibleFdtNode<'a>)],
    node_index: usize,
) -> Result<FallibleFdtNode<'a>> {
    let (node_depth, node) = nodes
        .get(node_index)
        .copied()
        .ok_or_else(|| irq_graph_error("interrupt node index is out of range"))?;

    // A node-local interrupt-parent overrides every ancestor default. Check
    // it before walking the tree, matching the Devicetree inheritance rules.
    if let Some(value) = raw_property(&node, "interrupt-parent")? {
        let bytes: [u8; 4] = value
            .try_into()
            .map_err(|_| irq_graph_error("interrupt-parent must contain one cell"))?;
        return resolve_phandle(nodes, u32::from_be_bytes(bytes));
    }

    // FDT all_nodes() is a depth-first pre-order walk. Walk the previously
    // visited nodes at successively smaller depths to inspect every ancestor,
    // including the root's default interrupt-parent property.
    let mut ancestor_depth = node_depth;
    let mut direct_parent = None;
    for (depth, ancestor) in nodes[..node_index].iter().rev() {
        if *depth >= ancestor_depth {
            continue;
        }
        if ancestor_depth == node_depth && direct_parent.is_none() {
            direct_parent = Some(*ancestor);
        }
        if let Some(value) = raw_property(ancestor, "interrupt-parent")? {
            let bytes: [u8; 4] = value
                .try_into()
                .map_err(|_| irq_graph_error("interrupt-parent must contain one cell"))?;
            let phandle = u32::from_be_bytes(bytes);
            return resolve_phandle(nodes, phandle);
        }
        ancestor_depth = *depth;
    }

    // The Device Tree default also permits a direct parent interrupt
    // controller when no inherited interrupt-parent property is declared.
    if let Some(parent) = direct_parent {
        if raw_property(&parent, "interrupt-controller")?.is_some() {
            return Ok(parent);
        }
    }

    let child_name = node.name().map(|value| value.name).unwrap_or("<invalid-node-name>");
    let parent_name = direct_parent
        .and_then(|parent| parent.name().ok().map(|name| name.name))
        .unwrap_or("<no-parent>");
    error!(
        "FDT IRQ parent unresolved: source_node={}, direct_parent={}, no interrupt-parent property or direct interrupt controller was found",
        child_name, parent_name
    );
    Err(irq_graph_error("interrupt has no inherited interrupt controller"))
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
    nodes: &[(usize, FallibleFdtNode<'a>)],
    node_index: usize,
) -> Result<Vec<IrqConnection>> {
    let (_, node) = nodes
        .get(node_index)
        .copied()
        .ok_or_else(|| irq_graph_error("IRQ controller node index is out of range"))?;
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

    let parent = inherited_interrupt_parent(nodes, node_index)?;
    require_interrupt_controller(&parent)?;
    let parent_phandle = node_phandle(&parent)?
        .ok_or_else(|| irq_graph_error("interrupt parent has no valid phandle"))?;

    // The H3 GIC advertises its own maintenance PPI while the root node also
    // inherits interrupt-parent = <&gic>. That PPI is intrinsic to the root
    // controller, not a cascade edge from the GIC to itself.
    if node_phandle(&node)? == Some(parent_phandle)
        && first_compatible(&node)? == "arm,gic-400"
    {
        return Ok(connections);
    }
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

        for (node_index, (_, node)) in nodes.iter().copied().enumerate() {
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

            // Build only interrupt domains with concrete implementations.
            // H3 R_INTC, Main PIO and R_PIO have real cascaded drivers; unknown
            // FDT domains are skipped rather than represented by Null.
            let Some(ic) = new_irqchip(compatible) else {
                warn!(
                    "ignoring unsupported interrupt controller: node={}, compatible={}, phandle={:#010x}",
                    node.name().map(|value| value.name).unwrap_or("<invalid-node-name>"),
                    compatible,
                    phandle
                );
                continue;
            };

            let _ = interrupt_cells(&node)?;
            let parents = parse_controller_connections(&nodes, node_index)?;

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
                let virq = {
                    let parent = self
                        .chips
                        .get_mut(parent_index)
                        .ok_or_else(|| irq_graph_error("resolved parent index is out of range"))?;
                    parent
                        .ic
                        .irq_configure(parent_interrupt)
                        .map_err(|_| irq_graph_error("parent controller rejected interrupt trigger configuration"))?;
                    parent
                        .ic
                        .irq_xlate(parent_interrupt)
                        .map_err(|_| irq_graph_error("parent controller rejected child interrupt specifier"))?
                };
                self.chips
                    .get_mut(current_index)
                    .ok_or_else(|| irq_graph_error("current child controller index is out of range"))?
                    .ic
                    .irq_parent_connected(parent_interrupt, virq);
                let descriptor = irq_desc
                    .get_mut(virq)
                    .ok_or_else(|| irq_graph_error("translated virtual IRQ exceeds descriptor table"))?;
                descriptor.basic.add_child_controller(current_index);
            }
        }

        Ok(())
    }
}

pub struct IrqChipCore {
    pub irq_chip_list: IrqChipList,
    pub irq_desc: [IrqDesc; 1024],
}

impl IrqChipCore {
    pub fn irq_eoi(&mut self, virq: u32) {
        let irq_desc = &self.irq_desc[virq as usize];
        let ic_idx = irq_desc.basic.ic_idx;
        let hwirq = irq_desc.basic.ic_irq;

        self.irq_chip_list.chips[ic_idx].ic.irq_eoi(hwirq)
    }

    pub fn irq_enable(&mut self, virq: u32) {
        let irq_desc = &self.irq_desc[virq as usize];
        let ic_idx = irq_desc.basic.ic_idx;
        let hwirq = irq_desc.basic.ic_irq;

        self.irq_chip_list.chips[ic_idx].ic.irq_enable(hwirq)
    }

    #[allow(unused)]
    pub fn irq_disable(&mut self, virq: u32) {
        let irq_desc = &self.irq_desc[virq as usize];
        let ic_idx = irq_desc.basic.ic_idx;
        let hwirq = irq_desc.basic.ic_irq;

        self.irq_chip_list.chips[ic_idx].ic.irq_disable(hwirq)
    }

    #[cfg(target_arch = "riscv64")]
    pub fn irq_to_virq(&self, ic_idx: usize, hwirq: u32) -> Option<usize> {
        self.irq_chip_list.chips[ic_idx].ic.irq_to_virq(hwirq)
    }

    pub fn irq_xlate(&self, ic_idx: usize, irq_data: &[u32]) -> Result<usize, Error> {
        let irq_data = parse_irq_cell(irq_data)?;
        self.irq_chip_list
            .chips
            .get(ic_idx)
            .ok_or_else(|| Error::new(EINVAL))?
            .ic
            .irq_xlate(irq_data)
    }

    /// Program the trigger type for a translated device IRQ before reserving it.
    pub fn irq_configure(&mut self, ic_idx: usize, irq_data: &[u32]) -> Result<(), Error> {
        let irq_data = parse_irq_cell(irq_data)?;
        self.irq_chip_list
            .chips
            .get_mut(ic_idx)
            .ok_or_else(|| Error::new(EINVAL))?
            .ic
            .irq_configure(irq_data)
            .map_err(|_| Error::new(EINVAL))
    }

    /// Dispatch one root VIRQ and iteratively drain every cascaded target.
    ///
    /// Controller handlers enqueue child VIRQs into a bounded FIFO. This avoids
    /// recursively borrowing the global IRQ_CHIP while a controller is already
    /// mutably borrowed, and permits multiple child controllers on one parent.
    pub fn trigger_virq(&mut self, virq: u32, token: &mut CleanLockToken) -> bool {
        let cascaded_root = self
            .irq_desc
            .get(virq as usize)
            .is_some_and(|desc| desc.handler.is_none() && !desc.basic.child_ic_indices.is_empty());
        let mut dispatch = IrqDispatch::new();
        if !dispatch.enqueue(virq) {
            error!("invalid root virtual IRQ {} rejected", virq);
            return false;
        }

        while let Some(current_virq) = dispatch.next() {
            let IrqChipCore {
                irq_chip_list,
                irq_desc,
            } = self;
            let Some(desc) = irq_desc.get_mut(current_virq as usize) else {
                error!("virtual IRQ {} is outside the descriptor table", current_virq);
                continue;
            };

            if desc.handler.is_some() {
                // A registered leaf handler retains precedence over cascades.
                // It may request a local controller ACK; perform that only
                // after the handler's mutable borrow has ended.
                let ic_idx = desc.basic.ic_idx;
                let hwirq = desc.basic.ic_irq;
                let mut ack = IrqAck::new();
                if let Some(handler) = desc.handler.as_mut() {
                    handler.irq_handler_with_ack(current_virq, token, &mut ack);
                }
                if ack.requested {
                    match irq_chip_list.chips.get_mut(ic_idx) {
                        Some(chip) => chip.ic.irq_eoi(hwirq),
                        None => {
                            error!(
                                "VIRQ {} requested ACK from missing controller {}",
                                current_virq, ic_idx
                            );
                        }
                    }
                }
                continue;
            }

            if desc.basic.child_ic_indices.is_empty() {
                irq_trigger(current_virq as u8, token);
                continue;
            }

            for child_ic_idx in desc.basic.child_ic_indices.iter().copied() {
                match irq_chip_list.chips.get_mut(child_ic_idx) {
                    Some(child) => child.ic.irq_handler_with_dispatch(
                        current_virq,
                        token,
                        &mut dispatch,
                    ),
                    None => {
                        error!(
                            "virtual IRQ {} references missing child controller {}",
                            current_virq, child_ic_idx
                        );
                    }
                }
            }
        }

        cascaded_root
    }

    pub fn init(&mut self, fdt_opt: Option<&Fdt>) -> Result<()> {
        for (i, desc) in self.irq_desc.iter_mut().enumerate() {
            desc.basic.idx = i;
            // The device tree can be reinitialized; do not retain stale
            // cascade links from a previous controller graph.
            desc.basic.child_ic_indices.clear();
        }
        if let Some(fdt) = fdt_opt {
            let fallible_fdt = crate::dtb::fallible_global_dtb()
                .ok_or_else(|| irq_graph_error("global FDT is unavailable"))?
                .map_err(|_| irq_graph_error("global FDT header is malformed"))?;
            self.irq_chip_list.init_inner1(&fallible_fdt)?;

            // Keep the controller hook's original FDT parameter for API
            // compatibility. Its structure has now passed a NoPanic walk.
            let _ = fdt;
        }
        let order = self.irq_chip_list.init_inner2()?;
        self.irq_chip_list
            .init_inner3(fdt_opt, &mut self.irq_desc, order)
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
    unsafe {
        IRQ_CHIP.irq_eoi(irq as u32);
    }
}

const INIT_HANDLER: Option<Box<dyn InterruptHandler>> = None;
const INIT_IRQ_DESC: IrqDesc = IrqDesc {
    basic: IrqDescItem {
        idx: 0,
        ic_idx: 0,
        ic_irq: 0,
        child_ic_indices: Vec::new(),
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
        error!("FDT IRQ controller initialization was rejected: {:?}", error);
    }
}

/// Register a handler only when its descriptor is both unused and unreserved.
///
/// Unlike the legacy logging-only wrapper, this reports failure so test probes
/// and transactional setup paths can roll back without publishing partial state.
pub fn try_register_irq(virq: u32, handler: Box<dyn InterruptHandler>) -> bool {
    if virq >= 1024 {
        error!("irq {} exceeds descriptor table", virq);
        return false;
    }

    unsafe {
        let descriptor = &mut IRQ_CHIP.irq_desc[virq as usize];
        if descriptor.handler.is_some() || descriptor.basic.used {
            return false;
        }

        descriptor.handler = Some(handler);
        true
    }
}

/// Remove a handler after its descriptor has been disabled.
///
/// This is intentionally restricted to unreserved descriptors. Callers must
/// disable the source first so no interrupt can race with handler removal.
pub fn unregister_irq(virq: u32) -> bool {
    if virq >= 1024 {
        return false;
    }

    unsafe {
        let descriptor = &mut IRQ_CHIP.irq_desc[virq as usize];
        if descriptor.basic.used {
            return false;
        }

        descriptor.handler.take().is_some()
    }
}

/// Compatibility wrapper for existing callers that do not need rollback.
pub fn register_irq(virq: u32, handler: Box<dyn InterruptHandler>) {
    if !try_register_irq(virq, handler) {
        error!("irq {} has already been registered or reserved!", virq);
    }
}

#[inline]
pub fn is_reserved(_cpu_id: LogicalCpuId, index: u8) -> bool {
    unsafe { IRQ_CHIP.irq_desc[index as usize].basic.used }
}

#[inline]
pub fn set_reserved(_cpu_id: LogicalCpuId, index: u8, reserved: bool) {
    unsafe {
        IRQ_CHIP.irq_desc[index as usize].basic.used = reserved;
        if reserved {
            IRQ_CHIP.irq_enable(index as u32);
        } else {
            IRQ_CHIP.irq_disable(index as u32);
        }
    }
}

pub fn available_irqs_iter(_cpu_id: LogicalCpuId) -> impl Iterator<Item = u8> + 'static {
    error!("available_irqs_iter has been called");
    0..0
}

#[cfg(test)]
mod tests {
    use super::{
        collect_nodes, inherited_interrupt_parent, parse_controller_connections,
        topological_order,
    };
    use crate::dtb::FallibleFdt;
    use alloc::vec::Vec;

    // Small in-memory DTB writer. Keeping the fixture synthetic makes the
    // ancestry tests independent of board-specific binary DTB files.
    struct TestNode {
        name: &'static str,
        properties: Vec<(&'static str, Vec<u8>)>,
        children: Vec<TestNode>,
    }

    impl TestNode {
        fn new(name: &'static str) -> Self {
            Self {
                name,
                properties: Vec::new(),
                children: Vec::new(),
            }
        }

        fn property(&mut self, name: &'static str, value: Vec<u8>) {
            self.properties.push((name, value));
        }

        fn string(&mut self, name: &'static str, value: &'static str) {
            let mut bytes = value.as_bytes().to_vec();
            bytes.push(0);
            self.property(name, bytes);
        }

        fn marker(&mut self, name: &'static str) {
            self.property(name, Vec::new());
        }

        fn cell(&mut self, name: &'static str, value: u32) {
            self.cells(name, &[value]);
        }

        fn cells(&mut self, name: &'static str, values: &[u32]) {
            let mut bytes = Vec::with_capacity(values.len() * 4);
            for value in values {
                bytes.extend_from_slice(&value.to_be_bytes());
            }
            self.property(name, bytes);
        }
    }

    fn collect_property_names(node: &TestNode, names: &mut Vec<&'static str>) {
        for (name, _) in &node.properties {
            if !names.contains(name) {
                names.push(name);
            }
        }
        for child in &node.children {
            collect_property_names(child, names);
        }
    }

    fn push_be32(bytes: &mut Vec<u8>, value: u32) {
        bytes.extend_from_slice(&value.to_be_bytes());
    }

    fn pad_to_word(bytes: &mut Vec<u8>) {
        while bytes.len() % 4 != 0 {
            bytes.push(0);
        }
    }

    fn emit_node(
        node: &TestNode,
        names: &[(&'static str, u32)],
        structure: &mut Vec<u8>,
    ) {
        push_be32(structure, 1); // FDT_BEGIN_NODE
        structure.extend_from_slice(node.name.as_bytes());
        structure.push(0);
        pad_to_word(structure);

        for (name, value) in &node.properties {
            push_be32(structure, 3); // FDT_PROP
            push_be32(
                structure,
                u32::try_from(value.len()).expect("fixture property length fits u32"),
            );
            let name_offset = names
                .iter()
                .find_map(|(candidate, offset)| (candidate == name).then_some(*offset))
                .expect("fixture property name was collected");
            push_be32(structure, name_offset);
            structure.extend_from_slice(value);
            pad_to_word(structure);
        }

        for child in &node.children {
            emit_node(child, names, structure);
        }
        push_be32(structure, 2); // FDT_END_NODE
    }

    fn build_dtb(root: &TestNode) -> Vec<u32> {
        let mut property_names = Vec::new();
        collect_property_names(root, &mut property_names);

        let mut strings = Vec::new();
        let mut name_offsets = Vec::new();
        for name in property_names {
            let offset =
                u32::try_from(strings.len()).expect("fixture strings table fits u32");
            name_offsets.push((name, offset));
            strings.extend_from_slice(name.as_bytes());
            strings.push(0);
        }

        let mut structure = Vec::new();
        emit_node(root, &name_offsets, &mut structure);
        push_be32(&mut structure, 9); // FDT_END

        const HEADER_SIZE: usize = 40;
        const RESERVATION_MAP_SIZE: usize = 16;
        let structure_offset = HEADER_SIZE + RESERVATION_MAP_SIZE;
        let strings_offset = structure_offset + structure.len();
        let unpadded_total_size = strings_offset + strings.len();
        let total_size = unpadded_total_size
            .checked_add(3)
            .expect("fixture DTB size does not overflow")
            & !3;

        let mut blob = Vec::with_capacity(total_size);
        for value in [
            0xD00D_FEED,
            u32::try_from(total_size).expect("fixture DTB fits u32"),
            u32::try_from(structure_offset).expect("structure offset fits u32"),
            u32::try_from(strings_offset).expect("strings offset fits u32"),
            u32::try_from(HEADER_SIZE).expect("reservation offset fits u32"),
            17, // version
            16, // last compatible version
            0,  // boot CPU id
            u32::try_from(strings.len()).expect("strings size fits u32"),
            u32::try_from(structure.len()).expect("structure size fits u32"),
        ] {
            push_be32(&mut blob, value);
        }

        // Empty, terminated memory-reservation map.
        blob.extend_from_slice(&[0; RESERVATION_MAP_SIZE]);
        blob.extend_from_slice(&structure);
        blob.extend_from_slice(&strings);
        pad_to_word(&mut blob);
        assert_eq!(blob.len(), total_size);

        blob.chunks_exact(4)
            .map(|word| u32::from_ne_bytes(word.try_into().expect("four-byte word")))
            .collect()
    }

    fn h3_irq_fixture(root_parent: u32, h3_linux_parent_overrides: bool) -> TestNode {
        let mut root = TestNode::new("");
        root.cell("interrupt-parent", root_parent);

        let mut gic = TestNode::new("interrupt-controller@1c81000");
        gic.string("compatible", "arm,gic-400");
        gic.marker("interrupt-controller");
        gic.cell("phandle", 1);
        gic.cell("#interrupt-cells", 3);
        // The GIC's maintenance PPI is intrinsic to the GIC itself.
        gic.cells("interrupts", &[1, 9, 4]);

        let mut soc = TestNode::new("soc");

        let mut r_intc = TestNode::new("interrupt-controller@1f00c00");
        r_intc.string("compatible", "allwinner,sun8i-h3-r-intc");
        r_intc.marker("interrupt-controller");
        r_intc.cell("phandle", 0x66);
        r_intc.cell("#interrupt-cells", 3);

        r_intc.cells("interrupts", &[0, 32, 4]);

        let mut pio = TestNode::new("pinctrl@1c20800");
        pio.string("compatible", "allwinner,sun8i-h3-pinctrl");
        pio.marker("interrupt-controller");
        pio.cell("phandle", 0x0A);
        pio.cell("#interrupt-cells", 3);
        if h3_linux_parent_overrides {
            // Current Linux DTS routes main PIO through the RTC-domain R_INTC.
            pio.cell("interrupt-parent", 0x66);
        }
        pio.cells("interrupts", &[0, 11, 4]);

        let mut r_pio = TestNode::new("pinctrl@1f02c00");
        r_pio.string("compatible", "allwinner,sun8i-h3-r-pinctrl");
        r_pio.marker("interrupt-controller");
        r_pio.cell("phandle", 0x67);
        r_pio.cell("#interrupt-cells", 3);
        if h3_linux_parent_overrides {
            r_pio.cell("interrupt-parent", 0x66);
        }
        r_pio.cells("interrupts", &[0, 45, 4]);

        let mut timer = TestNode::new("timer");
        timer.string("compatible", "arm,armv7-timer");
        // No local property: the root-level provider must be inherited.
        timer.cells("interrupts", &[1, 14, 4]);

        soc.children.extend([r_intc, pio, r_pio]);
        root.children.extend([gic, timer, soc]);
        root
    }

    fn node_index(
        nodes: &[(usize, crate::dtb::FallibleFdtNode<'_>)],
        name: &str,
    ) -> usize {
        nodes
            .iter()
            .position(|(_, node)| node.name().is_ok_and(|node_name| node_name.name == name))
            .expect("fixture node must exist")
    }

    fn controller_index(
        nodes: &[(usize, crate::dtb::FallibleFdtNode<'_>)],
        phandle: u32,
    ) -> usize {
        nodes
            .iter()
            .position(|(_, node)| {
                super::node_phandle(node).is_ok_and(|value| value == Some(phandle))
            })
            .expect("fixture controller phandle must exist")
    }

    #[test]
    fn resolves_h3_linux_local_parents_and_u_boot_inherited_defaults() {
        // The current Linux H3 DTS routes the main and RTC-domain PIO
        // interrupt controllers through R_INTC, while R_INTC itself inherits
        // the root GIC provider.
        let linux_words = build_dtb(&h3_irq_fixture(1, true));
        let linux_fdt =
            FallibleFdt::new_fallible(&linux_words).expect("valid synthetic Linux H3 FDT");
        let linux_nodes = collect_nodes(&linux_fdt).expect("collect Linux H3 FDT nodes");

        let timer_index = node_index(&linux_nodes, "timer");
        let timer_parent =
            inherited_interrupt_parent(&linux_nodes, timer_index).expect("root GIC default");
        assert_eq!(super::node_phandle(&timer_parent).unwrap(), Some(1));

        let r_intc_index = controller_index(&linux_nodes, 0x66);
        let r_intc_parent = inherited_interrupt_parent(&linux_nodes, r_intc_index)
            .expect("R_INTC inherits the root GIC provider");
        assert_eq!(super::node_phandle(&r_intc_parent).unwrap(), Some(1));

        let pio_index = controller_index(&linux_nodes, 0x0A);
        let pio_parent =
            inherited_interrupt_parent(&linux_nodes, pio_index).expect("main PIO local R_INTC");
        assert_eq!(super::node_phandle(&pio_parent).unwrap(), Some(0x66));
        let pio_connections =
            parse_controller_connections(&linux_nodes, pio_index).expect("main PIO parent edge");
        assert_eq!(pio_connections.len(), 1);
        assert_eq!(pio_connections[0].parent_phandle.as_u32(), 0x66);
        assert_eq!(
            pio_connections[0].parent_interrupt,
            Some(super::IrqCell::L3(0, 11, 4))
        );

        let r_pio_index = controller_index(&linux_nodes, 0x67);
        let r_pio_parent =
            inherited_interrupt_parent(&linux_nodes, r_pio_index).expect("R_PIO local R_INTC");
        assert_eq!(super::node_phandle(&r_pio_parent).unwrap(), Some(0x66));
        let r_pio_connections = parse_controller_connections(&linux_nodes, r_pio_index)
            .expect("R_PIO parent edge");
        assert_eq!(r_pio_connections.len(), 1);
        assert_eq!(r_pio_connections[0].parent_phandle.as_u32(), 0x66);
        assert_eq!(
            r_pio_connections[0].parent_interrupt,
            Some(super::IrqCell::L3(0, 45, 4))
        );

        // The pinned U-Boot DTB used by the QEMU boot path omits those local
        // overrides, so both PIO controllers inherit the root GIC default.
        let u_boot_words = build_dtb(&h3_irq_fixture(1, false));
        let u_boot_fdt =
            FallibleFdt::new_fallible(&u_boot_words).expect("valid synthetic U-Boot H3 FDT");
        let u_boot_nodes = collect_nodes(&u_boot_fdt).expect("collect U-Boot H3 FDT nodes");

        for phandle in [0x0A, 0x67] {
            let index = controller_index(&u_boot_nodes, phandle);
            let parent = inherited_interrupt_parent(&u_boot_nodes, index)
                .expect("PIO inherits root GIC provider when no local override exists");
            assert_eq!(super::node_phandle(&parent).unwrap(), Some(1));
            let connections =
                parse_controller_connections(&u_boot_nodes, index).expect("PIO GIC edge");
            assert_eq!(connections.len(), 1);
            assert_eq!(connections[0].parent_phandle.as_u32(), 1);
        }
    }

    #[test]
    fn gic_maintenance_ppi_does_not_create_a_self_parent_edge() {
        let words = build_dtb(&h3_irq_fixture(1, true));
        let fdt = FallibleFdt::new_fallible(&words).expect("valid synthetic H3 FDT");
        let nodes = collect_nodes(&fdt).expect("collect synthetic FDT nodes");
        let gic_index = controller_index(&nodes, 1);

        let connections =
            parse_controller_connections(&nodes, gic_index).expect("valid GIC self-PPI");
        assert!(
            connections.is_empty(),
            "the maintenance PPI must not become a graph edge back to the GIC"
        );
    }

    #[test]
    fn rejects_unresolved_inherited_interrupt_phandle() {
        let words = build_dtb(&h3_irq_fixture(0xDEAD_BEEF, true));
        let fdt = FallibleFdt::new_fallible(&words).expect("valid synthetic H3 FDT");
        let nodes = collect_nodes(&fdt).expect("collect synthetic FDT nodes");
        let timer_index = node_index(&nodes, "timer");

        assert!(inherited_interrupt_parent(&nodes, timer_index).is_err());
        assert!(parse_controller_connections(&nodes, timer_index).is_err());
    }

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
    fn one_parent_virq_retains_multiple_distinct_child_controllers() {
        let mut descriptor = super::IrqDescItem {
            idx: 0,
            ic_idx: 0,
            child_ic_indices: Vec::new(),
            ic_irq: 0,
            used: false,
        };

        descriptor.add_child_controller(3);
        descriptor.add_child_controller(7);
        descriptor.add_child_controller(3);

        assert_eq!(descriptor.child_ic_indices, alloc::vec![3, 7]);
    }

    #[test]
    fn dispatch_queue_is_fifo_bounded_and_rejects_invalid_virqs() {
        let mut dispatch = super::IrqDispatch::new();

        for virq in 0..super::IRQ_DISPATCH_CAPACITY as u32 {
            assert!(dispatch.enqueue(virq));
        }

        // Capacity is fixed for this root interrupt; no heap growth is allowed.
        assert!(!dispatch.enqueue(200));
        for virq in 0..super::IRQ_DISPATCH_CAPACITY as u32 {
            assert_eq!(dispatch.next(), Some(virq));
        }
        assert_eq!(dispatch.next(), None);

        let mut invalid = super::IrqDispatch::new();
        assert!(!invalid.enqueue(1024));
    }

}

