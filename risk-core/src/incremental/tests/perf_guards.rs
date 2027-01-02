#[cfg(not(debug_assertions))]
use super::super::kway::KWayMergeOutcome;
#[cfg(not(debug_assertions))]
use super::kway::{
    kway_test_burst_sparse, kway_test_burst64_f660, kway_test_lateabort,
    kway_test_long1_short63x64, kway_test_long16short48, kway_test_prep, kway_test_randruns,
    kway_test_teeth, kway_test_teeth_exact, kway_test_teethalt_64,
};
#[cfg(not(debug_assertions))]
use super::*;

#[cfg(not(debug_assertions))]
#[test]
fn issue193_r21_kway_budget_perf_guards() {
    TimingGuards::run(kway_budget_guards_round);
}

#[cfg(not(debug_assertions))]
fn kway_budget_guards_round(guards: &TimingGuards) {
    let gen_teeth = kway_test_teeth;
    let gen_teeth_exact = kway_test_teeth_exact;
    let gen_long16short48 = kway_test_long16short48;
    let gen_long1_short63x64 = kway_test_long1_short63x64;
    let gen_burst64_f660 = kway_test_burst64_f660;
    let gen_randruns = kway_test_randruns;
    let gen_teethalt_64 = kway_test_teethalt_64;
    let gen_lateabort = kway_test_lateabort;
    let gen_burst_sparse = kway_test_burst_sparse;
    let prep_kway = kway_test_prep;

    let _unit_perf_guard = unit_perf_write_guard();
    let d_perf = 100_000_usize;
    let mut scratch = MaterializeSortScratch::default();
    scratch.ensure_full_reserved();

    let run_budgeted = |arena: &mut Vec<MarkPairNode>,
                        buf: &mut Vec<u32>,
                        splits: &[u32],
                        scratch: &mut MaterializeSortScratch,
                        mm: u128,
                        xm: u128,
                        mi: u128,
                        xi: u128,
                        all_eq: bool| {
        let n = buf.len();
        let is_sparse = xm.saturating_sub(mm) > (n as u128).saturating_mul(4);
        match IncrementalAccountCache::try_link_kway_merge_into_avl(
            arena,
            buf,
            splits,
            &mut scratch.kway_heap,
            &mut scratch.kway_avl,
            true,
            is_sparse,
        ) {
            KWayMergeOutcome::Completed { root, top } => {
                std::hint::black_box((root, top));
            }
            KWayMergeOutcome::EarlyAbort => {
                IncrementalAccountCache::sample_sort_mark_pairs(
                    arena, buf, scratch, mm, xm, mi, xi, all_eq,
                );
                let root = IncrementalAccountCache::link_sorted_mark_pair_avl(
                    arena, buf, 0, n, EMPTY_NODE,
                );
                std::hint::black_box((root, buf[n - 1]));
            }
            KWayMergeOutcome::SuffixAbort { rem, sub_min_mark } => {
                let (sub_min_i, sub_max_i) = if all_eq { (sub_min_mark, xm) } else { (mi, xi) };
                IncrementalAccountCache::sample_sort_mark_pairs(
                    arena,
                    &mut buf[..rem],
                    scratch,
                    sub_min_mark,
                    xm,
                    sub_min_i,
                    sub_max_i,
                    all_eq,
                );
                let res = scratch.kway_avl.finish_slice_raw(arena, &buf[..rem]);
                std::hint::black_box(res);
            }
        }
    };

    // R22-P01/P02 (#193 / #250): paired alternating median with 1 untimed warmup
    // (`<= 1.150x` forced sample sort). Post-#250 (`active > 16 && !is_sparse` transition
    // window abort + `StreamAvlBuilder::finish_slice_raw` local stack on `SuffixAbort`),
    // measured arm64 ratios: `burst64_f660 d=2000 ~0.957x`, `d=3000 ~0.832x`, `d=10000 ~0.591x`,
    // `teeth_t65 d=2000 ~1.082x`, `long16short48 d=2000 ~1.086x`, `long1_short63x64 d=2000 ~1.062x`.
    for (d_small, min_left) in [(2_000_usize, 624_usize), (3_000, 952), (10_000, 3_088)] {
        let small_cases = [
            ("teeth_t65", gen_teeth(65, d_small)),
            ("long16short48", gen_long16short48(d_small)),
            ("burst64_f660", gen_burst64_f660(d_small)),
            ("long1_short63x64", gen_long1_short63x64(d_small)),
        ];
        for (label, pairs) in small_cases {
            let (mut arena, init_buf, splits, mm, xm, mi, xi, all_eq) = prep_kway(&pairs);
            let n = init_buf.len();
            let mut buf = init_buf.clone();
            // #287: the merge of burst64_f660 must stop as soon as the teeth begin (640, 960, and
            // 3,392 keys). That is checked as work, the keys it leaves to the sample sort. At
            // d=2,000 it is the only check: the whole call takes tens of microseconds there, and the abort plus a
            // second sort against one sort depends on the CPU (0.84x..1.08x on Alder Lake,
            // 1.09x..1.35x on Zen 3).
            if label == "burst64_f660" {
                let outcome = IncrementalAccountCache::try_link_kway_merge_into_avl(
                    &mut arena,
                    &mut buf,
                    &splits,
                    &mut scratch.kway_heap,
                    &mut scratch.kway_avl,
                    true,
                    xm.saturating_sub(mm) > (n as u128).saturating_mul(4),
                );
                let KWayMergeOutcome::SuffixAbort { rem, .. } = outcome else {
                    panic!("{label} d={d_small}: the budgeted merge must stop in the teeth");
                };
                assert!(
                    rem >= min_left,
                    "{label} d={d_small}: {rem} keys left to the sample sort, expected at least {min_left}"
                );
                if d_small == 2_000 {
                    continue;
                }
                buf.copy_from_slice(&init_buf);
            }
            // 1 untimed warmup before 11 alternating paired (budgeted, sample_sort) /
            // (sample_sort, budgeted) iterations.
            buf.copy_from_slice(&init_buf);
            run_budgeted(
                &mut arena,
                &mut buf,
                &splits,
                &mut scratch,
                mm,
                xm,
                mi,
                xi,
                all_eq,
            );
            buf.copy_from_slice(&init_buf);
            IncrementalAccountCache::sample_sort_mark_pairs(
                &mut arena,
                &mut buf,
                &mut scratch,
                mm,
                xm,
                mi,
                xi,
                all_eq,
            );
            let warm_root = IncrementalAccountCache::link_sorted_mark_pair_avl(
                &mut arena, &buf, 0, n, EMPTY_NODE,
            );
            std::hint::black_box(warm_root);

            const PAIRS_R22: usize = 21;
            let mut ratios = Vec::with_capacity(PAIRS_R22);
            for iter in 0..PAIRS_R22 {
                let (t_b, t_s) = if (iter & 1) == 0 {
                    buf.copy_from_slice(&init_buf);
                    let t0 = std::time::Instant::now();
                    run_budgeted(
                        &mut arena,
                        &mut buf,
                        &splits,
                        &mut scratch,
                        mm,
                        xm,
                        mi,
                        xi,
                        all_eq,
                    );
                    let dt_b = t0.elapsed().as_nanos();

                    buf.copy_from_slice(&init_buf);
                    let t1 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut arena,
                        &mut buf,
                        &mut scratch,
                        mm,
                        xm,
                        mi,
                        xi,
                        all_eq,
                    );
                    let root = IncrementalAccountCache::link_sorted_mark_pair_avl(
                        &mut arena, &buf, 0, n, EMPTY_NODE,
                    );
                    std::hint::black_box(root);
                    let dt_s = t1.elapsed().as_nanos();
                    (dt_b, dt_s)
                } else {
                    buf.copy_from_slice(&init_buf);
                    let t1 = std::time::Instant::now();
                    IncrementalAccountCache::sample_sort_mark_pairs(
                        &mut arena,
                        &mut buf,
                        &mut scratch,
                        mm,
                        xm,
                        mi,
                        xi,
                        all_eq,
                    );
                    let root = IncrementalAccountCache::link_sorted_mark_pair_avl(
                        &mut arena, &buf, 0, n, EMPTY_NODE,
                    );
                    std::hint::black_box(root);
                    let dt_s = t1.elapsed().as_nanos();

                    buf.copy_from_slice(&init_buf);
                    let t0 = std::time::Instant::now();
                    run_budgeted(
                        &mut arena,
                        &mut buf,
                        &splits,
                        &mut scratch,
                        mm,
                        xm,
                        mi,
                        xi,
                        all_eq,
                    );
                    let dt_b = t0.elapsed().as_nanos();
                    (dt_b, dt_s)
                };
                ratios.push((t_b * 1_000) / t_s.max(1));
            }
            ratios.sort_unstable();
            let med_ratio = ratios[PAIRS_R22 / 2];
            eprintln!(
                "R22-P01/P02 {label} d={d_small}: paired_med={:.3}x",
                med_ratio as f64 / 1_000.0
            );
            guards.check(
                med_ratio <= 1_150,
                format_args!(
                    "R22-P01/P02 {label} d={d_small}: paired median ratio ({:.3}x) > 1.150x forced sample sort",
                    med_ratio as f64 / 1_000.0
                ),
            );
        }
    }

    let cases = [
        (
            "randruns_8",
            gen_randruns(8, d_perf, 0x5241_4E44_u64 ^ 8),
            false,
        ),
        (
            "randruns_16",
            gen_randruns(16, d_perf, 0x5241_4E44_u64 ^ 16),
            false,
        ),
        ("teethalt_64", gen_teethalt_64(d_perf), false),
        ("lateabort_74_16", gen_lateabort(74, 16, d_perf), true),
    ];
    for (label, pairs, check_unbudgeted) in cases {
        let (mut arena, init_buf, splits, mm, xm, mi, xi, all_eq) = prep_kway(&pairs);
        let n = init_buf.len();
        let mut buf = init_buf.clone();
        let mut budgeted_min = u128::MAX;
        let mut ss_link_min = u128::MAX;
        let mut unbudgeted_min = u128::MAX;

        for _ in 0..7_usize {
            buf.copy_from_slice(&init_buf);
            let t0 = std::time::Instant::now();
            run_budgeted(
                &mut arena,
                &mut buf,
                &splits,
                &mut scratch,
                mm,
                xm,
                mi,
                xi,
                all_eq,
            );
            budgeted_min = budgeted_min.min(t0.elapsed().as_nanos());

            buf.copy_from_slice(&init_buf);
            let t1 = std::time::Instant::now();
            IncrementalAccountCache::sample_sort_mark_pairs(
                &mut arena,
                &mut buf,
                &mut scratch,
                mm,
                xm,
                mi,
                xi,
                all_eq,
            );
            let root = IncrementalAccountCache::link_sorted_mark_pair_avl(
                &mut arena, &buf, 0, n, EMPTY_NODE,
            );
            std::hint::black_box(root);
            ss_link_min = ss_link_min.min(t1.elapsed().as_nanos());

            if check_unbudgeted {
                buf.copy_from_slice(&init_buf);
                let t2 = std::time::Instant::now();
                let res = IncrementalAccountCache::try_link_kway_merge_into_avl(
                    &mut arena,
                    &mut buf,
                    &splits,
                    &mut scratch.kway_heap,
                    &mut scratch.kway_avl,
                    false,
                    false,
                );
                if let KWayMergeOutcome::Completed { root, top } = res {
                    std::hint::black_box((root, top));
                }
                unbudgeted_min = unbudgeted_min.min(t2.elapsed().as_nanos());
            }
        }
        eprintln!(
            "R22-01/02 {label} d={d_perf}: budgeted={budgeted_min} ns, ss_link={ss_link_min} ns, unbudgeted={unbudgeted_min} ns, ratio={:.3}x",
            (budgeted_min as f64) / (ss_link_min.max(1) as f64)
        );
        if check_unbudgeted {
            let best_ref = ss_link_min.min(unbudgeted_min);
            guards.check(
                budgeted_min.saturating_mul(100) <= best_ref.saturating_mul(110),
                format_args!(
                    "R22-02 {label}: budgeted ({budgeted_min} ns) > 1.10x min(ss_link={ss_link_min}, unbudgeted={unbudgeted_min})"
                ),
            );
        } else {
            guards.check(
                budgeted_min.saturating_mul(100) < ss_link_min.saturating_mul(115),
                format_args!(
                    "R22-01 {label}: budgeted ({budgeted_min} ns) >= 1.15x ss_link ({ss_link_min} ns)"
                ),
            );
        }
    }

    // R24-06 (#250 / R27-01): completed budgeted k-way merge vs unbudgeted merge on
    // displaced_16 (<= 1.120x). Under `#[cfg(not(debug_assertions))]`, restoring the
    // 5ddc1a6 (`mutKCS`) hot-loop call shape (inline `kway_check_window_abort`, copying
    // `local_stack` only inside `SuffixAbort`) keeps x86_64 at ~0.986x..1.059x (vs
    // 1.126x..1.162x with outlined `kway_check_and_save_abort`) and arm64 ~0.99x..1.02x.
    for &(d_kway_perf, iters) in &[(10_000_usize, 15_usize), (1_000_000_usize, 7_usize)] {
        let mut pairs: Vec<(u128, u128)> = (0..d_kway_perf)
            .map(|i| {
                let s = 100 + (i as u128) * 10;
                (s, s)
            })
            .collect();
        for j in 0..15_usize {
            let pos = (j + 1) * (d_kway_perf / 16);
            let tmp = pairs.remove(pos);
            pairs.insert(pos - 4, tmp);
        }
        let (mut arena, init_buf, splits, _, _, _, _, _) = prep_kway(&pairs);
        let mut buf = init_buf.clone();
        // 1 untimed warmup before alternating (on, off) / (off, on) iterations.
        buf.copy_from_slice(&init_buf);
        let res_warm = IncrementalAccountCache::try_link_kway_merge_into_avl(
            &mut arena,
            &mut buf,
            &splits,
            &mut scratch.kway_heap,
            &mut scratch.kway_avl,
            true,
            true,
        );
        assert!(
            matches!(res_warm, KWayMergeOutcome::Completed { .. }),
            "R24-06 displaced_16 d={d_kway_perf} must complete budgeted k-way merge"
        );
        buf.copy_from_slice(&init_buf);
        let res_warm_off = IncrementalAccountCache::try_link_kway_merge_into_avl(
            &mut arena,
            &mut buf,
            &splits,
            &mut scratch.kway_heap,
            &mut scratch.kway_avl,
            false,
            false,
        );
        if let KWayMergeOutcome::Completed { root, top } = res_warm_off {
            std::hint::black_box((root, top));
        }
        let mut ratios = Vec::with_capacity(iters);
        for iter in 0..iters {
            let (dt_on, dt_off) = if (iter & 1) == 0 {
                buf.copy_from_slice(&init_buf);
                let t_on = std::time::Instant::now();
                let res_on = IncrementalAccountCache::try_link_kway_merge_into_avl(
                    &mut arena,
                    &mut buf,
                    &splits,
                    &mut scratch.kway_heap,
                    &mut scratch.kway_avl,
                    true,
                    true,
                );
                let dt_on = t_on.elapsed().as_nanos();
                assert!(
                    matches!(res_on, KWayMergeOutcome::Completed { .. }),
                    "R24-06 displaced_16 d={d_kway_perf} must complete budgeted k-way merge"
                );

                buf.copy_from_slice(&init_buf);
                let t_off = std::time::Instant::now();
                let res_off = IncrementalAccountCache::try_link_kway_merge_into_avl(
                    &mut arena,
                    &mut buf,
                    &splits,
                    &mut scratch.kway_heap,
                    &mut scratch.kway_avl,
                    false,
                    false,
                );
                let dt_off = t_off.elapsed().as_nanos();
                if let KWayMergeOutcome::Completed { root, top } = res_off {
                    std::hint::black_box((root, top));
                }
                (dt_on, dt_off)
            } else {
                buf.copy_from_slice(&init_buf);
                let t_off = std::time::Instant::now();
                let res_off = IncrementalAccountCache::try_link_kway_merge_into_avl(
                    &mut arena,
                    &mut buf,
                    &splits,
                    &mut scratch.kway_heap,
                    &mut scratch.kway_avl,
                    false,
                    false,
                );
                let dt_off = t_off.elapsed().as_nanos();
                if let KWayMergeOutcome::Completed { root, top } = res_off {
                    std::hint::black_box((root, top));
                }

                buf.copy_from_slice(&init_buf);
                let t_on = std::time::Instant::now();
                let res_on = IncrementalAccountCache::try_link_kway_merge_into_avl(
                    &mut arena,
                    &mut buf,
                    &splits,
                    &mut scratch.kway_heap,
                    &mut scratch.kway_avl,
                    true,
                    true,
                );
                let dt_on = t_on.elapsed().as_nanos();
                assert!(
                    matches!(res_on, KWayMergeOutcome::Completed { .. }),
                    "R24-06 displaced_16 d={d_kway_perf} must complete budgeted k-way merge"
                );
                (dt_on, dt_off)
            };
            ratios.push((dt_on * 1_000) / dt_off.max(1));
        }
        ratios.sort_unstable();
        let med_ratio = ratios[iters / 2];
        eprintln!(
            "R24-06 displaced_16 d={d_kway_perf}: on/off paired_med={:.3}x",
            med_ratio as f64 / 1_000.0
        );
        guards.check(
            med_ratio <= 1_120,
            format_args!(
                "R24-06 displaced_16 d={d_kway_perf}: completed budgeted k-way on/off paired_med={:.3}x > 1.120x",
                med_ratio as f64 / 1_000.0
            ),
        );
    }

    // R24-02 (#208 / R27-01): disp16, disp64 (shifts 4, 16, half-run), and lateteeth64x74 at
    // d = 3,000 and 8,192 must stay <= 1.150x forced k-way. With `mutKCS` hot-loop call
    // shape in release, x86_64 `disp16_s4` drops from 1.159x..1.226x to ~1.045x.
    let gen_disp_sparse = |runs_k: usize, n: usize, shift: usize| -> Vec<(u128, u128)> {
        let mut pairs: Vec<(u128, u128)> = (0..n)
            .map(|i| {
                let s = 100 + (i as u128) * 10;
                (s, s)
            })
            .collect();
        for j in 0..(runs_k - 1) {
            let pos = (j + 1) * (n / runs_k);
            let tmp = pairs.remove(pos);
            pairs.insert(pos.saturating_sub(shift), tmp);
        }
        pairs
    };
    for &d_pre in &[3_000_usize, 8_192] {
        let h16 = (d_pre / 16) / 2;
        let h64 = (d_pre / 64) / 2;
        let mut r24_02_cases: Vec<(String, Vec<(u128, u128)>)> = Vec::new();
        for &(runs_k, half) in &[(16_usize, h16), (64_usize, h64)] {
            for &shift in &[4_usize, 16, half] {
                r24_02_cases.push((
                    format!("disp{runs_k}_s{shift}"),
                    gen_disp_sparse(runs_k, d_pre, shift),
                ));
            }
        }
        r24_02_cases.push(("lateteeth64x74".to_string(), gen_lateabort(74, 64, d_pre)));
        for (label, pairs) in r24_02_cases {
            let (mut arena, init_buf, splits, mm, xm, mi, xi, all_eq) = prep_kway(&pairs);
            let mut buf = init_buf.clone();
            // 1 untimed warmup before alternating iterations.
            buf.copy_from_slice(&init_buf);
            run_budgeted(
                &mut arena,
                &mut buf,
                &splits,
                &mut scratch,
                mm,
                xm,
                mi,
                xi,
                all_eq,
            );
            buf.copy_from_slice(&init_buf);
            let res_warm = IncrementalAccountCache::try_link_kway_merge_into_avl(
                &mut arena,
                &mut buf,
                &splits,
                &mut scratch.kway_heap,
                &mut scratch.kway_avl,
                false,
                false,
            );
            if let KWayMergeOutcome::Completed { root, top } = res_warm {
                std::hint::black_box((root, top));
            }
            const PAIRS_R22: usize = 21;
            let mut ratios = Vec::with_capacity(PAIRS_R22);
            for iter in 0..PAIRS_R22 {
                let (dt_on, dt_off) = if (iter & 1) == 0 {
                    buf.copy_from_slice(&init_buf);
                    let t0 = std::time::Instant::now();
                    run_budgeted(
                        &mut arena,
                        &mut buf,
                        &splits,
                        &mut scratch,
                        mm,
                        xm,
                        mi,
                        xi,
                        all_eq,
                    );
                    let dt_on = t0.elapsed().as_nanos();

                    buf.copy_from_slice(&init_buf);
                    let t1 = std::time::Instant::now();
                    let res = IncrementalAccountCache::try_link_kway_merge_into_avl(
                        &mut arena,
                        &mut buf,
                        &splits,
                        &mut scratch.kway_heap,
                        &mut scratch.kway_avl,
                        false,
                        false,
                    );
                    if let KWayMergeOutcome::Completed { root, top } = res {
                        std::hint::black_box((root, top));
                    }
                    let dt_off = t1.elapsed().as_nanos();
                    (dt_on, dt_off)
                } else {
                    buf.copy_from_slice(&init_buf);
                    let t1 = std::time::Instant::now();
                    let res = IncrementalAccountCache::try_link_kway_merge_into_avl(
                        &mut arena,
                        &mut buf,
                        &splits,
                        &mut scratch.kway_heap,
                        &mut scratch.kway_avl,
                        false,
                        false,
                    );
                    if let KWayMergeOutcome::Completed { root, top } = res {
                        std::hint::black_box((root, top));
                    }
                    let dt_off = t1.elapsed().as_nanos();

                    buf.copy_from_slice(&init_buf);
                    let t0 = std::time::Instant::now();
                    run_budgeted(
                        &mut arena,
                        &mut buf,
                        &splits,
                        &mut scratch,
                        mm,
                        xm,
                        mi,
                        xi,
                        all_eq,
                    );
                    let dt_on = t0.elapsed().as_nanos();
                    (dt_on, dt_off)
                };
                ratios.push((dt_on * 1_000) / dt_off.max(1));
            }
            ratios.sort_unstable();
            let med_ratio = ratios[PAIRS_R22 / 2];
            eprintln!(
                "R24-02 {label} d={d_pre}: budgeted/kway paired_med={:.3}x",
                med_ratio as f64 / 1_000.0
            );
            guards.check(
                med_ratio <= 1_150,
                format_args!(
                    "R24-02 {label} d={d_pre}: budgeted/kway paired_med={:.3}x > 1.150x",
                    med_ratio as f64 / 1_000.0
                ),
            );
        }
    }

    // #202 (R26-04): release paired-median pins vs forced k-way (<= 1.150x) for:
    // - sparse teeth_5_1 & teeth_9_1 at d = 131_073 & 200_000,
    // - burst_16_400 (sparse & dense, fixed 400 & proportional 6.4%) at d = 262_144 & 500_000.
    let mut pin_vs_forced_kway = |label: &str, pairs: &[(u128, u128)]| {
        let (mut arena, init_buf, splits, mm, xm, mi, xi, all_eq) = prep_kway(pairs);
        let mut buf = init_buf.clone();
        buf.copy_from_slice(&init_buf);
        run_budgeted(
            &mut arena,
            &mut buf,
            &splits,
            &mut scratch,
            mm,
            xm,
            mi,
            xi,
            all_eq,
        );
        buf.copy_from_slice(&init_buf);
        let warm_off = IncrementalAccountCache::try_link_kway_merge_into_avl(
            &mut arena,
            &mut buf,
            &splits,
            &mut scratch.kway_heap,
            &mut scratch.kway_avl,
            false,
            false,
        );
        assert!(matches!(warm_off, KWayMergeOutcome::Completed { .. }));

        let mut ratios = Vec::with_capacity(11);
        for iter in 0..11_usize {
            let (dt_on, dt_off) = if (iter & 1) == 0 {
                buf.copy_from_slice(&init_buf);
                let t0 = std::time::Instant::now();
                run_budgeted(
                    &mut arena,
                    &mut buf,
                    &splits,
                    &mut scratch,
                    mm,
                    xm,
                    mi,
                    xi,
                    all_eq,
                );
                let d0 = t0.elapsed().as_nanos();

                buf.copy_from_slice(&init_buf);
                let t1 = std::time::Instant::now();
                let res = IncrementalAccountCache::try_link_kway_merge_into_avl(
                    &mut arena,
                    &mut buf,
                    &splits,
                    &mut scratch.kway_heap,
                    &mut scratch.kway_avl,
                    false,
                    false,
                );
                let d1 = t1.elapsed().as_nanos().max(1);
                if let KWayMergeOutcome::Completed { root, top } = res {
                    std::hint::black_box((root, top));
                }
                (d0, d1)
            } else {
                buf.copy_from_slice(&init_buf);
                let t1 = std::time::Instant::now();
                let res = IncrementalAccountCache::try_link_kway_merge_into_avl(
                    &mut arena,
                    &mut buf,
                    &splits,
                    &mut scratch.kway_heap,
                    &mut scratch.kway_avl,
                    false,
                    false,
                );
                let d1 = t1.elapsed().as_nanos().max(1);
                if let KWayMergeOutcome::Completed { root, top } = res {
                    std::hint::black_box((root, top));
                }

                buf.copy_from_slice(&init_buf);
                let t0 = std::time::Instant::now();
                run_budgeted(
                    &mut arena,
                    &mut buf,
                    &splits,
                    &mut scratch,
                    mm,
                    xm,
                    mi,
                    xi,
                    all_eq,
                );
                let d0 = t0.elapsed().as_nanos();
                (d0, d1)
            };
            ratios.push((dt_on * 1_000) / dt_off);
        }
        ratios.sort_unstable();
        let med = ratios[5];
        eprintln!(
            "#202 (R26-04) {label}: budgeted/kway paired_med={:.3}x",
            med as f64 / 1_000.0
        );
        guards.check(
            med <= 1_150,
            format_args!(
                "#202 (R26-04) {label}: budgeted/kway paired_med={:.3}x > 1.150x",
                med as f64 / 1_000.0
            ),
        );
    };

    for &d_mid in &[131_073_usize, 200_000] {
        for &t in &[5_usize, 9] {
            let sparse = gen_teeth_exact(t, d_mid, 10);
            pin_vs_forced_kway(&format!("teeth_{t}_1_sparse_d{d_mid}"), &sparse);
        }
    }
    for &d_burst in &[262_144_usize, 500_000] {
        let burst_fix_sparse = gen_burst_sparse(16, 400, d_burst);
        let burst_fix_dense: Vec<(u128, u128)> = burst_fix_sparse
            .iter()
            .map(|&(m, _)| {
                let v = 100 + (m - 100) / 10;
                (v, v)
            })
            .collect();
        pin_vs_forced_kway(
            &format!("burst_16_400_fix_dense_d{d_burst}"),
            &burst_fix_dense,
        );
        pin_vs_forced_kway(
            &format!("burst_16_400_fix_sparse_d{d_burst}"),
            &burst_fix_sparse,
        );

        let prop_len = (d_burst * 400) / 100_000;
        let burst_prop_sparse = gen_burst_sparse(16, prop_len, d_burst);
        let burst_prop_dense: Vec<(u128, u128)> = burst_prop_sparse
            .iter()
            .map(|&(m, _)| {
                let v = 100 + (m - 100) / 10;
                (v, v)
            })
            .collect();
        pin_vs_forced_kway(
            &format!("burst_16_400_prop_dense_d{d_burst}"),
            &burst_prop_dense,
        );
        pin_vs_forced_kway(
            &format!("burst_16_400_prop_sparse_d{d_burst}"),
            &burst_prop_sparse,
        );
    }
}

#[cfg(not(debug_assertions))]
#[test]
fn issue233_disjoint_run_dispatch_vs_kway_perf_guards() {
    TimingGuards::run(disjoint_run_dispatch_round);
}

#[cfg(not(debug_assertions))]
fn disjoint_run_dispatch_round(guards: &TimingGuards) {
    let _unit_perf_guard = unit_perf_write_guard();
    let mut scratch = MaterializeSortScratch::default();
    scratch.ensure_full_reserved();

    // R25-13 / R26-02 / R27-05 (#233): standalone release guard for public multi-run dispatch
    // (link_multi_runs_into_avl) vs forced k-way merge using paired alternating median
    // (1 untimed warmup + 11 paired iterations, <= 1.100x).
    // Measured release distributions (pub/kway):
    // - arm64: blocks8ov0 dense 0.88x..0.96x, sparse 0.93x..0.99x;
    //          blocks64ov0 dense 0.88x..0.95x, sparse 0.88x..0.97x;
    //          blocks8ov2 dense/sparse (d >= 8,192) 0.99x..1.03x.
    // - x86_64 (`mutKCS` hot-loop call shape, R27-01): blocks8ov2 1.009x..1.012x (vs
    //   1.101x..1.151x with outlined `kway_check_and_save_abort`); blocks8ov0/blocks64ov0 <= 1.06x.
    let gen_blocks_ov = |k_blk: usize, ov: usize, d: usize, step: u128| -> Vec<(u128, u128)> {
        let mut pairs = Vec::with_capacity(d);
        let base_per = d / k_blk;
        let extra = d % k_blk;
        let stride = base_per.saturating_sub(ov).max(1);
        for b in 0..k_blk {
            let len = base_per + usize::from(b < extra);
            let rev_blk = k_blk - 1 - b;
            for i in 0..len {
                let m = if ov > 0 {
                    100 + (((rev_blk * stride + i) * 2 + (b & 1)) as u128) * step
                } else {
                    100 + ((rev_blk * (base_per + 2) + i) as u128) * step
                };
                pairs.push((m, m));
            }
        }
        pairs
    };
    let mut pin_disjoint_dispatch_vs_kway =
        |label: &str, pairs: &[(u128, u128)], max_ratio: u128| {
            let (mut arena, init_buf, splits, mm, xm, mi, xi, all_eq) = kway_test_prep(pairs);
            let d = init_buf.len();
            let is_sparse = xm.saturating_sub(mm) > (d as u128).saturating_mul(4);
            let mut buf = init_buf.clone();
            // 1 untimed warmup of both paths.
            let _ = IncrementalAccountCache::link_multi_runs_into_avl(
                &mut arena,
                &mut buf,
                &splits,
                &mut scratch,
                mm,
                xm,
                mi,
                xi,
                all_eq,
            );
            buf.copy_from_slice(&init_buf);
            let warm_kw = IncrementalAccountCache::try_link_kway_merge_into_avl(
                &mut arena,
                &mut buf,
                &splits,
                &mut scratch.kway_heap,
                &mut scratch.kway_avl,
                false,
                is_sparse,
            );
            assert!(matches!(warm_kw, KWayMergeOutcome::Completed { .. }));

            const PAIRS_233: usize = 11;
            let mut ratios = Vec::with_capacity(PAIRS_233);
            for iter in 0..PAIRS_233 {
                let (dt_pub, dt_kw) = if (iter & 1) == 0 {
                    buf.copy_from_slice(&init_buf);
                    let t0 = std::time::Instant::now();
                    let r0 = IncrementalAccountCache::link_multi_runs_into_avl(
                        &mut arena,
                        &mut buf,
                        &splits,
                        &mut scratch,
                        mm,
                        xm,
                        mi,
                        xi,
                        all_eq,
                    );
                    let d0 = t0.elapsed().as_nanos().max(1);
                    std::hint::black_box(r0);

                    buf.copy_from_slice(&init_buf);
                    let t1 = std::time::Instant::now();
                    let r1 = IncrementalAccountCache::try_link_kway_merge_into_avl(
                        &mut arena,
                        &mut buf,
                        &splits,
                        &mut scratch.kway_heap,
                        &mut scratch.kway_avl,
                        false,
                        is_sparse,
                    );
                    let d1 = t1.elapsed().as_nanos().max(1);
                    assert!(matches!(r1, KWayMergeOutcome::Completed { .. }));
                    (d0, d1)
                } else {
                    buf.copy_from_slice(&init_buf);
                    let t1 = std::time::Instant::now();
                    let r1 = IncrementalAccountCache::try_link_kway_merge_into_avl(
                        &mut arena,
                        &mut buf,
                        &splits,
                        &mut scratch.kway_heap,
                        &mut scratch.kway_avl,
                        false,
                        is_sparse,
                    );
                    let d1 = t1.elapsed().as_nanos().max(1);
                    assert!(matches!(r1, KWayMergeOutcome::Completed { .. }));

                    buf.copy_from_slice(&init_buf);
                    let t0 = std::time::Instant::now();
                    let r0 = IncrementalAccountCache::link_multi_runs_into_avl(
                        &mut arena,
                        &mut buf,
                        &splits,
                        &mut scratch,
                        mm,
                        xm,
                        mi,
                        xi,
                        all_eq,
                    );
                    let d0 = t0.elapsed().as_nanos().max(1);
                    std::hint::black_box(r0);
                    (d0, d1)
                };
                ratios.push((dt_pub * 1_000) / dt_kw);
            }
            ratios.sort_unstable();
            let med = ratios[PAIRS_233 / 2];
            eprintln!(
                "R25-13/R26-02 (#233) {label}: dispatch/kway paired_med={:.3}x",
                med as f64 / 1_000.0
            );
            guards.check(
                med <= max_ratio,
                format_args!(
                    "R25-13/R26-02 (#233) {label}: dispatch/kway paired_med={:.3}x > {:.3}x",
                    med as f64 / 1_000.0,
                    max_ratio as f64 / 1_000.0
                ),
            );
        };

    for &(k_blk, ov, shape_name) in &[
        (8_usize, 0_usize, "blocks8ov0"),
        (64_usize, 0_usize, "blocks64ov0"),
        (8_usize, 2_usize, "blocks8ov2"),
    ] {
        for &(kind, step) in &[("dense", 1_u128), ("sparse", 10_u128)] {
            let ds: &[usize] = if ov == 0 {
                &[2_730, 5_120, 8_192, 10_000, 32_768, 32_769, 100_000]
            } else {
                &[8_192, 10_000, 32_768, 32_769, 100_000]
            };
            for &d_disj in ds {
                let pairs = gen_blocks_ov(k_blk, ov, d_disj, step);
                pin_disjoint_dispatch_vs_kway(
                    &format!("{shape_name}_{kind}_d{d_disj}"),
                    &pairs,
                    1_100,
                );
            }
        }
    }
    for &(ov, label) in &[(0_usize, "blocks8ov0"), (2_usize, "blocks8ov2")] {
        let pairs_lo = gen_blocks_ov(8, ov, 32_768, 10);
        let pairs_hi = gen_blocks_ov(8, ov, 32_769, 10);
        let (mut a_lo, b_lo_init, sp_lo, mm_lo, xm_lo, mi_lo, xi_lo, eq_lo) =
            kway_test_prep(&pairs_lo);
        let (mut a_hi, b_hi_init, sp_hi, mm_hi, xm_hi, mi_hi, xi_hi, eq_hi) =
            kway_test_prep(&pairs_hi);
        let mut b_lo = b_lo_init.clone();
        let mut b_hi = b_hi_init.clone();
        let _ = IncrementalAccountCache::link_multi_runs_into_avl(
            &mut a_lo,
            &mut b_lo,
            &sp_lo,
            &mut scratch,
            mm_lo,
            xm_lo,
            mi_lo,
            xi_lo,
            eq_lo,
        );
        let _ = IncrementalAccountCache::link_multi_runs_into_avl(
            &mut a_hi,
            &mut b_hi,
            &sp_hi,
            &mut scratch,
            mm_hi,
            xm_hi,
            mi_hi,
            xi_hi,
            eq_hi,
        );
        let mut ratios = Vec::with_capacity(11);
        for iter in 0..11_usize {
            let (dt_lo, dt_hi) = if (iter & 1) == 0 {
                b_lo.copy_from_slice(&b_lo_init);
                let t0 = std::time::Instant::now();
                let r0 = IncrementalAccountCache::link_multi_runs_into_avl(
                    &mut a_lo,
                    &mut b_lo,
                    &sp_lo,
                    &mut scratch,
                    mm_lo,
                    xm_lo,
                    mi_lo,
                    xi_lo,
                    eq_lo,
                );
                let d0 = t0.elapsed().as_nanos().max(1);
                std::hint::black_box(r0);

                b_hi.copy_from_slice(&b_hi_init);
                let t1 = std::time::Instant::now();
                let r1 = IncrementalAccountCache::link_multi_runs_into_avl(
                    &mut a_hi,
                    &mut b_hi,
                    &sp_hi,
                    &mut scratch,
                    mm_hi,
                    xm_hi,
                    mi_hi,
                    xi_hi,
                    eq_hi,
                );
                let d1 = t1.elapsed().as_nanos().max(1);
                std::hint::black_box(r1);
                (d0, d1)
            } else {
                b_hi.copy_from_slice(&b_hi_init);
                let t1 = std::time::Instant::now();
                let r1 = IncrementalAccountCache::link_multi_runs_into_avl(
                    &mut a_hi,
                    &mut b_hi,
                    &sp_hi,
                    &mut scratch,
                    mm_hi,
                    xm_hi,
                    mi_hi,
                    xi_hi,
                    eq_hi,
                );
                let d1 = t1.elapsed().as_nanos().max(1);
                std::hint::black_box(r1);

                b_lo.copy_from_slice(&b_lo_init);
                let t0 = std::time::Instant::now();
                let r0 = IncrementalAccountCache::link_multi_runs_into_avl(
                    &mut a_lo,
                    &mut b_lo,
                    &sp_lo,
                    &mut scratch,
                    mm_lo,
                    xm_lo,
                    mi_lo,
                    xi_lo,
                    eq_lo,
                );
                let d0 = t0.elapsed().as_nanos().max(1);
                std::hint::black_box(r0);
                (d0, d1)
            };
            ratios.push((dt_hi * 32_768 * 1_000) / (dt_lo * 32_769));
        }
        ratios.sort_unstable();
        let med = ratios[5];
        eprintln!(
            "R25-13 (#233) {label} 32768->32769 per_key={:.3}x",
            med as f64 / 1_000.0
        );
        guards.check(
            med <= 1_150,
            format_args!(
                "R25-13 (#233) {label} 32768->32769 per_key={:.3}x > 1.150x",
                med as f64 / 1_000.0
            ),
        );
    }
}
