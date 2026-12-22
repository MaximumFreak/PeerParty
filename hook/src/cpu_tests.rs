use super::*;

#[test]
fn clamps_system_info_and_processor_counts() {
    let mut info = SystemInfo {
        number_of_processors: 16,
        active_processor_mask: 0xFFFF,
        ..Default::default()
    };
    clamp_system_info(&mut info, 8);
    assert_eq!(info.number_of_processors, 8);
    assert_eq!(info.active_processor_mask, 0x00FF);

    // Non-contiguous affinity mask keeps the lowest `cap` set bits.
    assert_eq!(clamp_mask(0b1010_1010, 2), 0b0000_1010);
    assert_eq!(clamp_mask(0b1010, 4), 0b1010);

    // Never inflates a smaller machine.
    let mut small = SystemInfo {
        number_of_processors: 4,
        active_processor_mask: 0xF,
        ..Default::default()
    };
    clamp_system_info(&mut small, 8);
    assert_eq!(small.number_of_processors, 4);
    assert_eq!(small.active_processor_mask, 0xF);

    assert_eq!(clamp_processor_count(0, 16, 6), 6);
    assert_eq!(clamp_processor_count(ALL_PROCESSOR_GROUPS, 16, 6), 6);
    assert_eq!(
        clamp_processor_count(1, 16, 6),
        16,
        "other groups untouched"
    );
    assert_eq!(clamp_processor_count(0, 4, 6), 4, "never inflates");
    assert_eq!(clamp_processor_count(0, 16, 0), 16, "0 disables");
}

#[test]
fn win32_logical_processor_struct_layouts() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<SystemLogicalProcessorInformation>(), 32);
        assert_eq!(
            std::mem::offset_of!(SystemLogicalProcessorInformation, relationship),
            8
        );
        assert_eq!(
            std::mem::offset_of!(SystemLogicalProcessorInformation, reserved),
            16
        );
        assert_eq!(std::mem::size_of::<GroupAffinity>(), 16);
        assert_eq!(std::mem::offset_of!(GroupAffinity, group), 8);
        assert_eq!(std::mem::size_of::<ProcessorGroupInfo>(), 48);
        assert_eq!(
            std::mem::offset_of!(ProcessorGroupInfo, active_processor_mask),
            40
        );
    }
    #[cfg(target_pointer_width = "32")]
    {
        assert_eq!(std::mem::size_of::<SystemLogicalProcessorInformation>(), 24);
        assert_eq!(
            std::mem::offset_of!(SystemLogicalProcessorInformation, relationship),
            4
        );
        assert_eq!(
            std::mem::offset_of!(SystemLogicalProcessorInformation, reserved),
            8
        );
        assert_eq!(std::mem::size_of::<GroupAffinity>(), 12);
        assert_eq!(std::mem::offset_of!(GroupAffinity, group), 4);
        assert_eq!(std::mem::size_of::<ProcessorGroupInfo>(), 44);
        assert_eq!(
            std::mem::offset_of!(ProcessorGroupInfo, active_processor_mask),
            40
        );
    }
}

fn lpi_entry(mask: usize, relationship: u32) -> SystemLogicalProcessorInformation {
    SystemLogicalProcessorInformation {
        processor_mask: mask,
        relationship,
        reserved: [0; 2],
    }
}

#[test]
fn clamps_logical_processor_info_smt_and_siblings() {
    // 8 physical SMT cores (16 logical processors), per-core L1, shared L3, NUMA, package.
    let mut entries = Vec::new();
    for core in 0..8 {
        let mask = 0b11usize << (core * 2);
        entries.push(lpi_entry(mask, RELATION_PROCESSOR_CORE));
        entries.push(lpi_entry(mask, RELATION_CACHE));
    }
    entries.push(lpi_entry(0xFFFF, RELATION_CACHE));
    entries.push(lpi_entry(0xFFFF, RELATION_NUMA_NODE));
    entries.push(lpi_entry(0xFFFF, RELATION_PROCESSOR_PACKAGE));

    let kept = clamp_logical_processor_info(&mut entries, 6);
    let retained = &entries[..kept];
    let core_masks: Vec<usize> = retained
        .iter()
        .filter(|e| e.relationship == RELATION_PROCESSOR_CORE)
        .map(|e| e.processor_mask)
        .collect();
    assert_eq!(core_masks, vec![0x0003, 0x000C, 0x0030]);

    let cache_masks: Vec<usize> = retained
        .iter()
        .filter(|e| e.relationship == RELATION_CACHE)
        .map(|e| e.processor_mask)
        .collect();
    assert_eq!(cache_masks, vec![0x0003, 0x000C, 0x0030, 0x003F]);

    let numa_masks: Vec<usize> = retained
        .iter()
        .filter(|e| e.relationship == RELATION_NUMA_NODE)
        .map(|e| e.processor_mask)
        .collect();
    assert_eq!(numa_masks, vec![0x003F]);

    let pkg_masks: Vec<usize> = retained
        .iter()
        .filter(|e| e.relationship == RELATION_PROCESSOR_PACKAGE)
        .map(|e| e.processor_mask)
        .collect();
    assert_eq!(pkg_masks, vec![0x003F]);

    // Non-contiguous SMT sibling pairs keep whole physical cores together.
    let mut non_contig = vec![
        lpi_entry(0x0101, RELATION_PROCESSOR_CORE),
        lpi_entry(0x0202, RELATION_PROCESSOR_CORE),
        lpi_entry(0x0404, RELATION_PROCESSOR_CORE),
        lpi_entry(0x0808, RELATION_PROCESSOR_CORE),
        lpi_entry(0x0F0F, RELATION_PROCESSOR_PACKAGE),
    ];
    let kept_nc = clamp_logical_processor_info(&mut non_contig, 4);
    assert_eq!(kept_nc, 3);
    assert_eq!(non_contig[0].processor_mask, 0x0101);
    assert_eq!(non_contig[1].processor_mask, 0x0202);
    assert_eq!(non_contig[2].processor_mask, 0x0303);

    // Odd cap on SMT keeps 2 full physical cores + 1 thread on the 3rd core.
    let mut odd = vec![
        lpi_entry(0x0003, RELATION_PROCESSOR_CORE),
        lpi_entry(0x000C, RELATION_PROCESSOR_CORE),
        lpi_entry(0x0030, RELATION_PROCESSOR_CORE),
        lpi_entry(0x00C0, RELATION_PROCESSOR_CORE),
    ];
    let kept_odd = clamp_logical_processor_info(&mut odd, 5);
    assert_eq!(kept_odd, 3);
    assert_eq!(odd[0].processor_mask, 0x0003);
    assert_eq!(odd[1].processor_mask, 0x000C);
    assert_eq!(odd[2].processor_mask, 0x0010);

    // Empty, cap == 0, and smaller machine are no-ops.
    let mut empty: Vec<SystemLogicalProcessorInformation> = Vec::new();
    assert_eq!(clamp_logical_processor_info(&mut empty, 4), 0);

    let mut small = vec![
        lpi_entry(0x0003, RELATION_PROCESSOR_CORE),
        lpi_entry(0x000C, RELATION_PROCESSOR_CORE),
        lpi_entry(0x000F, RELATION_PROCESSOR_PACKAGE),
    ];
    let snapshot = small.clone();
    assert_eq!(clamp_logical_processor_info(&mut small, 0), 3);
    assert_eq!(small, snapshot);
    assert_eq!(clamp_logical_processor_info(&mut small, 8), 3);
    assert_eq!(small, snapshot);
}

fn push_ex_processor_record(buf: &mut Vec<u8>, rel: u32, groups: &[(u16, usize)]) {
    let size = 32 + groups.len() * GROUP_AFFINITY_SIZE;
    let start = buf.len();
    buf.resize(start + size, 0);
    buf[start..start + 4].copy_from_slice(&rel.to_ne_bytes());
    buf[start + 4..start + 8].copy_from_slice(&(size as u32).to_ne_bytes());
    buf[start + 30..start + 32].copy_from_slice(&(groups.len() as u16).to_ne_bytes());
    for (i, &(group, mask)) in groups.iter().enumerate() {
        let ga = start + 32 + i * GROUP_AFFINITY_SIZE;
        buf[ga..ga + USIZE_SIZE].copy_from_slice(&mask.to_ne_bytes());
        buf[ga + USIZE_SIZE..ga + USIZE_SIZE + 2].copy_from_slice(&group.to_ne_bytes());
    }
}

fn push_ex_cache_record(buf: &mut Vec<u8>, groups: &[(u16, usize)], explicit_count: bool) {
    let size = 40 + groups.len() * GROUP_AFFINITY_SIZE;
    let start = buf.len();
    buf.resize(start + size, 0);
    buf[start..start + 4].copy_from_slice(&RELATION_CACHE.to_ne_bytes());
    buf[start + 4..start + 8].copy_from_slice(&(size as u32).to_ne_bytes());
    let raw_count = if explicit_count {
        groups.len() as u16
    } else {
        0u16
    };
    buf[start + 38..start + 40].copy_from_slice(&raw_count.to_ne_bytes());
    for (i, &(group, mask)) in groups.iter().enumerate() {
        let ga = start + 40 + i * GROUP_AFFINITY_SIZE;
        buf[ga..ga + USIZE_SIZE].copy_from_slice(&mask.to_ne_bytes());
        buf[ga + USIZE_SIZE..ga + USIZE_SIZE + 2].copy_from_slice(&group.to_ne_bytes());
    }
}

fn push_ex_numa_record(buf: &mut Vec<u8>, rel: u32, groups: &[(u16, usize)], explicit_count: bool) {
    let size = 32 + groups.len() * GROUP_AFFINITY_SIZE;
    let start = buf.len();
    buf.resize(start + size, 0);
    buf[start..start + 4].copy_from_slice(&rel.to_ne_bytes());
    buf[start + 4..start + 8].copy_from_slice(&(size as u32).to_ne_bytes());
    let raw_count = if explicit_count {
        groups.len() as u16
    } else {
        0u16
    };
    buf[start + 30..start + 32].copy_from_slice(&raw_count.to_ne_bytes());
    for (i, &(group, mask)) in groups.iter().enumerate() {
        let ga = start + 32 + i * GROUP_AFFINITY_SIZE;
        buf[ga..ga + USIZE_SIZE].copy_from_slice(&mask.to_ne_bytes());
        buf[ga + USIZE_SIZE..ga + USIZE_SIZE + 2].copy_from_slice(&group.to_ne_bytes());
    }
}

fn push_ex_group_record(buf: &mut Vec<u8>, max_groups: u16, infos: &[(u8, u8, usize)]) {
    let size = 32 + infos.len() * PROCESSOR_GROUP_INFO_SIZE;
    let start = buf.len();
    buf.resize(start + size, 0);
    buf[start..start + 4].copy_from_slice(&RELATION_GROUP.to_ne_bytes());
    buf[start + 4..start + 8].copy_from_slice(&(size as u32).to_ne_bytes());
    buf[start + 8..start + 10].copy_from_slice(&max_groups.to_ne_bytes());
    buf[start + 10..start + 12].copy_from_slice(&(infos.len() as u16).to_ne_bytes());
    for (i, &(max_p, active_p, mask)) in infos.iter().enumerate() {
        let gi = start + 32 + i * PROCESSOR_GROUP_INFO_SIZE;
        buf[gi] = max_p;
        buf[gi + 1] = active_p;
        buf[gi + 40..gi + 40 + USIZE_SIZE].copy_from_slice(&mask.to_ne_bytes());
    }
}

fn parse_ex_records(buf: &[u8]) -> Vec<(u32, &[u8])> {
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + EX_HEADER_SIZE <= buf.len() {
        let rel = read_u32(buf, off).unwrap_or(u32::MAX);
        let size = read_u32(buf, off + 4).unwrap_or(0) as usize;
        assert!(size >= EX_HEADER_SIZE && off + size <= buf.len());
        out.push((rel, &buf[off..off + size]));
        off += size;
    }
    assert_eq!(off, buf.len());
    out
}

#[test]
fn clamps_logical_processor_info_ex_all_and_individual_relations() {
    // 1. RelationAll stream: 8 SMT cores (16 threads), per-core L1 + shared L3, NUMA,
    //    package, and group info.
    let mut all_buf = Vec::new();
    for core in 0..8 {
        let mask = 0b11usize << (core * 2);
        push_ex_processor_record(&mut all_buf, RELATION_PROCESSOR_CORE, &[(0, mask)]);
        push_ex_cache_record(&mut all_buf, &[(0, mask)], false);
    }
    push_ex_cache_record(&mut all_buf, &[(0, 0xFFFF)], true);
    push_ex_numa_record(&mut all_buf, RELATION_NUMA_NODE, &[(0, 0xFFFF)], false);
    push_ex_processor_record(&mut all_buf, RELATION_PROCESSOR_PACKAGE, &[(0, 0xFFFF)]);
    push_ex_group_record(&mut all_buf, 1, &[(16, 16, 0xFFFF)]);

    let new_len = clamp_logical_processor_info_ex(&mut all_buf, 6);
    let recs = parse_ex_records(&all_buf[..new_len]);

    let core_masks: Vec<usize> = recs
        .iter()
        .filter(|(r, _)| *r == RELATION_PROCESSOR_CORE)
        .filter_map(|(_, b)| read_usize(b, 32))
        .collect();
    assert_eq!(core_masks, vec![0x0003, 0x000C, 0x0030]);

    let cache_masks: Vec<usize> = recs
        .iter()
        .filter(|(r, _)| *r == RELATION_CACHE)
        .filter_map(|(_, b)| read_usize(b, 40))
        .collect();
    assert_eq!(cache_masks, vec![0x0003, 0x000C, 0x0030, 0x003F]);

    let numa_masks: Vec<usize> = recs
        .iter()
        .filter(|(r, _)| *r == RELATION_NUMA_NODE)
        .filter_map(|(_, b)| read_usize(b, 32))
        .collect();
    assert_eq!(numa_masks, vec![0x003F]);

    let pkg_masks: Vec<usize> = recs
        .iter()
        .filter(|(r, _)| *r == RELATION_PROCESSOR_PACKAGE)
        .filter_map(|(_, b)| read_usize(b, 32))
        .collect();
    assert_eq!(pkg_masks, vec![0x003F]);

    let grp = recs
        .iter()
        .find(|(r, _)| *r == RELATION_GROUP)
        .map(|(_, b)| *b);
    assert!(grp.is_some());
    if let Some(g) = grp {
        assert_eq!(read_u16(g, 10), Some(1));
        assert_eq!(g[32], 6); // MaximumProcessorCount
        assert_eq!(g[33], 6); // ActiveProcessorCount
        assert_eq!(read_usize(g, 72), Some(0x003F));
    }

    // 2. Multi-group RelationGroup clamps group 0 and collapses ActiveGroupCount to 1.
    let mut grp_buf = Vec::new();
    push_ex_group_record(&mut grp_buf, 2, &[(16, 16, 0xFFFF), (16, 16, 0xFFFF)]);
    let grp_len = clamp_logical_processor_info_ex(&mut grp_buf, 8);
    assert_eq!(grp_len, grp_buf.len());
    assert_eq!(read_u16(&grp_buf, 8), Some(1));
    assert_eq!(read_u16(&grp_buf, 10), Some(1));
    assert_eq!(grp_buf[32], 8);
    assert_eq!(grp_buf[33], 8);
    assert_eq!(read_usize(&grp_buf, 72), Some(0x00FF));

    // 2b. Multi-group RelationGroup with cap > group 0 clamps secondary groups and drops tail.
    let mut grp3_buf = Vec::new();
    push_ex_group_record(
        &mut grp3_buf,
        3,
        &[(8, 8, 0x00FF), (8, 8, 0x00FF), (8, 8, 0x00FF)],
    );
    let grp3_len = clamp_logical_processor_info_ex(&mut grp3_buf, 12);
    assert_eq!(grp3_len, grp3_buf.len());
    assert_eq!(read_u16(&grp3_buf, 8), Some(2));
    assert_eq!(read_u16(&grp3_buf, 10), Some(2));
    assert_eq!(grp3_buf[32], 8);
    assert_eq!(grp3_buf[33], 8);
    assert_eq!(read_usize(&grp3_buf, 72), Some(0x00FF));
    let g1_off = 32 + PROCESSOR_GROUP_INFO_SIZE;
    assert_eq!(grp3_buf[g1_off], 4);
    assert_eq!(grp3_buf[g1_off + 1], 4);
    assert_eq!(read_usize(&grp3_buf, g1_off + 40), Some(0x000F));

    // 3. Multi-group RelationProcessorCore drops group 1 records once cap is met in group 0,
    //    and caps across groups when cap exceeds group 0.
    let mut mg_buf = Vec::new();
    push_ex_processor_record(&mut mg_buf, RELATION_PROCESSOR_CORE, &[(0, 0x0003)]);
    push_ex_processor_record(&mut mg_buf, RELATION_PROCESSOR_CORE, &[(0, 0x000C)]);
    push_ex_processor_record(&mut mg_buf, RELATION_PROCESSOR_CORE, &[(1, 0x0003)]);
    push_ex_processor_record(&mut mg_buf, RELATION_PROCESSOR_CORE, &[(1, 0x000C)]);

    let mut mg_cap4 = mg_buf.clone();
    let len4 = clamp_logical_processor_info_ex(&mut mg_cap4, 4);
    let recs4 = parse_ex_records(&mg_cap4[..len4]);
    assert_eq!(recs4.len(), 2);
    assert_eq!(read_u16(recs4[0].1, 32 + USIZE_SIZE), Some(0));
    assert_eq!(read_u16(recs4[1].1, 32 + USIZE_SIZE), Some(0));

    let mut mg_cap6 = mg_buf;
    let len6 = clamp_logical_processor_info_ex(&mut mg_cap6, 6);
    let recs6 = parse_ex_records(&mg_cap6[..len6]);
    assert_eq!(recs6.len(), 3);
    let total_logical: u32 = recs6
        .iter()
        .filter_map(|(_, b)| read_usize(b, 32))
        .map(usize::count_ones)
        .sum();
    assert_eq!(total_logical, 6);

    // 4. Standalone RelationCache query (without RelationProcessorCore) clamps masks & drops.
    let mut cache_buf = Vec::new();
    push_ex_cache_record(&mut cache_buf, &[(0, 0x0003)], false);
    push_ex_cache_record(&mut cache_buf, &[(0, 0x000C)], false);
    push_ex_cache_record(&mut cache_buf, &[(0, 0x0030)], false);
    push_ex_cache_record(&mut cache_buf, &[(0, 0x003F)], true);
    let cache_len = clamp_logical_processor_info_ex(&mut cache_buf, 4);
    let cache_recs = parse_ex_records(&cache_buf[..cache_len]);
    let standalone_masks: Vec<usize> = cache_recs
        .iter()
        .filter_map(|(_, b)| read_usize(b, 40))
        .collect();
    assert_eq!(standalone_masks, vec![0x0003, 0x000C, 0x000F]);

    // 5. Empty, cap == 0, and smaller machine are no-ops (never inflate).
    let mut empty = Vec::new();
    assert_eq!(clamp_logical_processor_info_ex(&mut empty, 4), 0);

    let mut small = Vec::new();
    push_ex_processor_record(&mut small, RELATION_PROCESSOR_CORE, &[(0, 0x0003)]);
    push_ex_processor_record(&mut small, RELATION_PROCESSOR_CORE, &[(0, 0x000C)]);
    push_ex_group_record(&mut small, 1, &[(4, 4, 0x000F)]);
    let snapshot = small.clone();
    assert_eq!(
        clamp_logical_processor_info_ex(&mut small, 0),
        snapshot.len()
    );
    assert_eq!(small, snapshot);
    assert_eq!(
        clamp_logical_processor_info_ex(&mut small, 8),
        snapshot.len()
    );
    assert_eq!(small, snapshot);
}
