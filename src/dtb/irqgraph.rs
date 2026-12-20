use super::{FallibleFdt, FallibleFdtNode};
use alloc::vec::Vec;
use fdt::properties::PHandle;
use syscall::{Error, Result, EINVAL};

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub enum IrqCell {
    L1(u32),
    L2(u32, u32),
    L3(u32, u32, u32),
}

pub struct IrqConnection {
    pub parent_phandle: PHandle,
    pub parent: usize, // parent idx in chiplist
    pub parent_interrupt: Option<IrqCell>,
}

// Build a deterministic parent-before-child order. Each child is released only
// after all of its distinct parent controllers have been initialized.
pub(crate) fn topological_order(parent_indices: &[Vec<usize>]) -> Option<Vec<usize>> {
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

pub(crate) fn irq_graph_error(message: &str) -> Error {
    error!("invalid FDT IRQ controller graph: {}", message);
    Error::new(EINVAL)
}

pub(crate) fn collect_nodes<'a>(fdt: &FallibleFdt<'a>) -> Result<Vec<FallibleFdtNode<'a>>> {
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

pub(crate) fn raw_property<'a>(node: &FallibleFdtNode<'a>, name: &str) -> Result<Option<&'a [u8]>> {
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

pub(crate) fn node_phandle(node: &FallibleFdtNode<'_>) -> Result<Option<u32>> {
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

pub(crate) fn first_compatible<'a>(node: &FallibleFdtNode<'a>) -> Result<&'a str> {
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

pub(crate) fn interrupt_cells(node: &FallibleFdtNode<'_>) -> Result<usize> {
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
    decode_legacy_interrupt(bytes, cells, 0)
        .ok_or_else(|| irq_graph_error("truncated or malformed interrupt specifier"))
}

pub(crate) fn parse_controller_connections<'a>(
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

#[cfg(test)]
mod tests {

    use super::*;
    use alloc::vec::Vec;

    fn append_be32(bytes: &mut Vec<u8>, value: u32) {
        bytes.extend_from_slice(&value.to_be_bytes());
    }

    fn align_fdt_block(bytes: &mut Vec<u8>) {
        while bytes.len() % 4 != 0 {
            bytes.push(0);
        }
    }

    fn append_node_start(structure: &mut Vec<u8>, name: &str) {
        append_be32(structure, 1);
        structure.extend_from_slice(name.as_bytes());
        structure.push(0);
        align_fdt_block(structure);
    }

    fn append_node_end(structure: &mut Vec<u8>) {
        append_be32(structure, 2);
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

        append_be32(structure, 3);
        append_be32(structure, value.len() as u32);
        append_be32(structure, name_offset);
        structure.extend_from_slice(value);
        align_fdt_block(structure);
    }

    fn encode_cells(cells: &[u32]) -> Vec<u8> {
        cells.iter().flat_map(|cell| cell.to_be_bytes()).collect()
    }


// Build an IRQ graph fixture independently of MMIO layout. Property bytes
    // are supplied verbatim so malformed phandles and interrupt records reach
    // the exact production graph decoder under test.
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
            super::interrupt_specifier_fallible(&fdt, node, 0)?;
        Ok((parent.as_u32(), specifier))
    }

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

    #[test]
    fn rejects_unsupported_or_truncated_interrupt_specifiers() {
        assert_eq!(decode_legacy_interrupt(&[], 0, 0), None);
        assert_eq!(decode_legacy_interrupt(&[0; 16], 4, 0), None);
        assert_eq!(decode_legacy_interrupt(&[0; 5], 1, 0), None);
        assert_eq!(decode_legacy_interrupt(&[0; 4], 2, 0), None);
    }

    #[test]
    fn rejects_interrupt_specifier_indices_outside_the_property() {
        assert_eq!(decode_legacy_interrupt(&[0, 0, 0, 5], 1, 1), None);
        assert_eq!(decode_legacy_interrupt(&[0; 8], 2, usize::MAX), None);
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
    fn rejects_two_node_and_longer_cycles() {
        assert_eq!(
            topological_order(&[alloc::vec![1], alloc::vec![0]]),
            None
        );
        assert_eq!(
            topological_order(&[
                alloc::vec![2],
                alloc::vec![0],
                alloc::vec![1],
            ]),
            None
        );
    }

    #[test]
    fn preserves_disconnected_roots_and_multi_parent_ordering() {
        let parents = [
            alloc::vec![],
            alloc::vec![0],
            alloc::vec![],
            alloc::vec![1, 2],
            alloc::vec![3],
        ];
        let order = topological_order(&parents).expect("acyclic IRQ graph");
        let position = |node| order.iter().position(|value| *value == node).unwrap();
        assert!(position(0) < position(1));
        assert!(position(1) < position(3));
        assert!(position(2) < position(3));
        assert!(position(3) < position(4));
    }

}
