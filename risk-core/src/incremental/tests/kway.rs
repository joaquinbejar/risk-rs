use super::super::kway::KWayMergeOutcome;
use super::avl::assert_freshly_materialized_bf_only_neg1_or_0;
use super::*;

#[cfg(not(debug_assertions))]
pub(super) fn kway_test_randruns(k: usize, n: usize, seed: u64) -> Vec<(u128, u128)> {
    let mut runs = vec![Vec::new(); k];
    for i in 0..n {
        let r = (IncrementalAccountCache::sample_sort_mix64((i as u64) ^ seed) as usize) % k;
        let m = 100 + (i as u128);
        runs[r].push((m, m));
    }
    let mut v = Vec::with_capacity(n);
    for run in runs {
        v.extend(run);
    }
    v
}

#[cfg(not(debug_assertions))]
pub(super) fn kway_test_teethalt_64(n: usize) -> Vec<(u128, u128)> {
    let t = 64_usize;
    let per = n / t;
    let mut v = Vec::with_capacity(per * t);
    for r in 0..t {
        for lvl in 0..per {
            let phase = if (lvl & 1) == 0 { r } else { (t - 1) - r };
            let m = 100 + (lvl * t + phase) as u128;
            v.push((m, m));
        }
    }
    v
}

pub(super) fn kway_test_lateabort(pct: usize, t: usize, n: usize) -> Vec<(u128, u128)> {
    let raw_prefix = (n * pct) / 100;
    let rem = n - raw_prefix;
    let per = rem / t;
    let tail_len = per * t;
    let prefix_len = n - tail_len;
    let mut v = Vec::with_capacity(n);
    for i in 0..prefix_len {
        let m = 100 + (i as u128);
        v.push((m, m));
    }
    for r in 0..t {
        for lvl in 0..per {
            let m = 100 + (prefix_len + lvl * t + r) as u128;
            v.push((m, m));
        }
    }
    v
}

#[cfg(not(debug_assertions))]
pub(super) fn kway_test_teeth(t: usize, n: usize) -> Vec<(u128, u128)> {
    let per = n / t;
    let mut v = Vec::with_capacity(per * t);
    for r in 0..t {
        for lvl in 0..per {
            let m = 100 + (lvl * t + r) as u128;
            v.push((m, m));
        }
    }
    v
}

#[cfg(not(debug_assertions))]
pub(super) fn kway_test_teeth_exact(t: usize, n: usize, step: u128) -> Vec<(u128, u128)> {
    let mut v = Vec::with_capacity(n);
    let base_per = n / t;
    let extra = n % t;
    for r in 0..t {
        let cnt = base_per + usize::from(r < extra);
        for lvl in 0..cnt {
            let m = 100 + ((lvl * t + r) as u128) * step;
            v.push((m, m));
        }
    }
    v
}

#[cfg(not(debug_assertions))]
pub(super) fn kway_test_long16short48(n: usize) -> Vec<(u128, u128)> {
    let short_runs = 48_usize;
    let short_len = 64_usize.min((n / 2) / short_runs);
    let short_total = short_runs * short_len;
    let long_per = (n - short_total) / 16;
    let mut v = Vec::with_capacity(n);
    for r in 0..16_usize {
        for lvl in 0..long_per {
            let m = 100 + ((lvl * 16 + r) * 2) as u128;
            v.push((m, m));
        }
    }
    for sr in 0..short_runs {
        for j in 0..short_len {
            let m = 100 + ((j * short_runs + sr) * 2 + 1) as u128;
            v.push((m, m));
        }
    }
    v
}

#[cfg(not(debug_assertions))]
pub(super) fn kway_test_long1_short63x64(n: usize) -> Vec<(u128, u128)> {
    let short_runs = 63_usize;
    let short_len = 64_usize.min((n / 2) / short_runs);
    let long_len = n - short_runs * short_len;
    let mut v = Vec::with_capacity(n);
    for i in 0..long_len {
        let m = 100 + (i as u128) * 2;
        v.push((m, m));
    }
    for sr in 0..short_runs {
        for j in 0..short_len {
            let m = 100 + ((j * short_runs + sr) * 2 + 1) as u128;
            v.push((m, m));
        }
    }
    v
}

#[cfg(not(debug_assertions))]
pub(super) fn kway_test_burst64_f660(n: usize) -> Vec<(u128, u128)> {
    let t = 64_usize;
    let raw_prefix = (n * 660) / 1000;
    let rem = n - raw_prefix;
    let per = rem / t;
    let tail_len = per * t;
    let prefix_len = n - tail_len;
    let mut v = Vec::with_capacity(n);
    for i in 0..prefix_len {
        let m = 100 + (i as u128);
        v.push((m, m));
    }
    for r in 0..t {
        for lvl in 0..per {
            let m = 100 + (prefix_len + lvl * t + r) as u128;
            v.push((m, m));
        }
    }
    v
}

pub(super) fn kway_test_burst_sparse(t: usize, burst_len: usize, n: usize) -> Vec<(u128, u128)> {
    let total_burst = t * burst_len;
    let prefix_len = n - total_burst;
    let mut v = Vec::with_capacity(n);
    for i in 0..prefix_len {
        let m = 100 + (i as u128) * 10;
        v.push((m, m));
    }
    for r in 0..t {
        for lvl in 0..burst_len {
            let m = 100 + ((prefix_len + lvl * t + r) as u128) * 10;
            v.push((m, m));
        }
    }
    v
}

#[test]
fn issue193_r21_kway_budget_counters_and_parity() {
    let _read_guard = unit_perf_read_guard();
    let tiers = LinearTierTable::flat(1_000, 500, 1).unwrap();
    let sem = FillSubsetSemantics::WorstCaseFillSubset;
    let ft = FeeTreatment::Adr0014;
    let mk_ord = |mark: u128, index: u128| RestingOrderExposure {
        instrument_id: InstrumentId(0),
        kind: InstrumentKind::Spot,
        side: Side::Buy,
        qty_lots: 1,
        limit_price_ticks: 90,
        mark_price_ticks: mark,
        index_price_ticks: index,
        lot_size: 1,
        contract_num: 1,
        contract_den: 1,
        tick_size: 1,
        frag_loss_quanta: 0,
        raw_loss_quanta: 0,
        res_excluded: false,
        res_quanta: 0,
    };
    let d_kway = if cfg!(debug_assertions) {
        20_000_usize
    } else {
        100_000_usize
    };
    let check_case = |label: &str, pairs: &[(u128, u128)], exp_hits: u64, exp_aborts: u64| {
        let orders: Vec<RestingOrderExposure> =
            pairs.iter().rev().map(|&(m, i)| mk_ord(m, i)).collect();
        let mut oracle = std::collections::BTreeMap::<(u128, u128), u64>::new();
        for &(m, i) in pairs {
            *oracle.entry((m, i)).or_insert(0) += 1;
        }
        let mut cache =
            IncrementalAccountCache::new(AccountId(193), sem, ft, tiers.clone()).unwrap();
        cache.reserve_resting_capacity(orders.len() + 8);
        cache.rebuild(&[], &orders, 1);
        let line_idx = cache.lines.get_idx(InstrumentId(0)).unwrap();
        cache.materialize_line_mark_heap(line_idx);
        validate_line_avl_state(&cache, line_idx, &oracle);
        assert_freshly_materialized_bf_only_neg1_or_0(
            &cache,
            cache.lines.posless_heap_root[line_idx],
        );
        assert_eq!(
            cache.materialize_scratch.kway_merge_hits, exp_hits,
            "{label}: kway_merge_hits mismatch"
        );
        assert_eq!(
            cache.materialize_scratch.kway_merge_aborts, exp_aborts,
            "{label}: kway_merge_aborts mismatch"
        );
    };

    // lowtail65 (random 1..=65 followed by ascending 1_000..) -> kway_merge_hits == 1
    {
        let mut tail: Vec<u128> = (1..=65_u128).collect();
        for i in (1..65_usize).rev() {
            let j = (IncrementalAccountCache::sample_sort_mix64((i as u64) ^ 0xCAFE_BABE) as usize)
                % (i + 1);
            tail.swap(i, j);
        }
        let mut v: Vec<(u128, u128)> = tail.into_iter().map(|m| (m, m)).collect();
        v.extend((0..(d_kway - 65)).map(|i| (1_000 + (i as u128), 1_000 + (i as u128))));
        check_case("lowtail65", &v, 1, 0);
    }

    // teeth T=4 -> completes via k-way (hits == 1, aborts == 0)
    {
        let t = 4_usize;
        let per = d_kway / t;
        let mut v = Vec::with_capacity(per * t);
        for r in 0..t {
            for lvl in 0..per {
                let m = 100 + (lvl * t + r) as u128;
                v.push((m, m));
            }
        }
        check_case("teeth_t4", &v, 1, 0);
    }

    // displaced_s4 -> complete via k-way (hits == 1, aborts == 0)
    {
        let mut v: Vec<(u128, u128)> = (0..d_kway)
            .map(|i| (100 + (i as u128), 100 + (i as u128)))
            .collect();
        for j in 0..4_usize {
            let pos = (j + 1) * (d_kway / 5);
            let tmp = v.remove(pos);
            v.insert(pos - 4, tmp);
        }
        check_case("displaced_s4", &v, 1, 0);
    }

    // blocks8_ov1key -> complete via k-way (hits == 1, aborts == 0)
    {
        let per = d_kway / 8;
        let mut v = Vec::with_capacity(d_kway);
        for blk in 0..8_usize {
            let base = blk * per;
            for j in 0..per {
                let m = if blk + 1 < 8 && j == per - 1 {
                    100 + ((base + per) * 2 + 1) as u128
                } else {
                    100 + ((base + j) * 2) as u128
                };
                v.push((m, m));
            }
        }
        check_case("blocks8_ov1key", &v, 1, 0);
    }

    // batches5x64 (long1 + 5x64 short overlapping runs) -> complete via k-way (hits == 1, aborts == 0)
    {
        let long_len = d_kway - 5 * 64;
        let mut v: Vec<(u128, u128)> = (0..long_len)
            .map(|i| {
                let m = 100 + (i as u128) * 2;
                (m, m)
            })
            .collect();
        for r in 0..5_usize {
            for j in 0..64_usize {
                let m = 100 + ((j * 5 + r) * 2 + 1) as u128;
                v.push((m, m));
            }
        }
        check_case("batches5x64", &v, 1, 0);
    }

    // long2_short8x32 (packed) and long2_short48x64 (scattered) -> complete via k-way (hits == 1, aborts == 0)
    for &(sr, sl, scattered) in &[(8_usize, 32_usize, false), (48, 64, true)] {
        let long_len = (d_kway - sr * sl) / 2;
        let mut v = Vec::with_capacity(d_kway);
        for r in 0..2_usize {
            for lvl in 0..long_len {
                let m = 100 + ((lvl * 2 + r) * 2) as u128;
                v.push((m, m));
            }
        }
        if scattered {
            let span_per_short = (long_len * 4) / sr;
            for r in 0..sr {
                let base = r * span_per_short;
                for j in 0..sl {
                    let m = 100 + ((base + j * 2) + 1) as u128;
                    v.push((m, m));
                }
            }
        } else {
            for r in 0..sr {
                for j in 0..sl {
                    let m = 100 + ((j * sr + r) * 2 + 1) as u128;
                    v.push((m, m));
                }
            }
        }
        check_case(&format!("long2_short{sr}x{sl}"), &v, 1, 0);
    }

    // teeth_t5, teeth_t8, teeth_t16, long16short48 -> abort early to sample_sort (hits == 0, aborts == 1)
    for &t in &[5_usize, 8, 16] {
        let per = d_kway / t;
        let mut v = Vec::with_capacity(per * t);
        for r in 0..t {
            for lvl in 0..per {
                let m = 100 + (lvl * t + r) as u128;
                v.push((m, m));
            }
        }
        check_case(&format!("teeth_t{t}"), &v, 0, 1);
    }
    {
        let short_total = 48 * 64;
        let long_per = (d_kway - short_total) / 16;
        let mut v = Vec::with_capacity(d_kway);
        for r in 0..16_usize {
            for lvl in 0..long_per {
                let m = 100 + ((lvl * 16 + r) * 2) as u128;
                v.push((m, m));
            }
        }
        for sr in 0..48_usize {
            for j in 0..64_usize {
                let m = 100 + ((j * 48 + sr) * 2 + 1) as u128;
                v.push((m, m));
            }
        }
        check_case("long16short48", &v, 0, 1);
    }

    let gen_burst_sparse = kway_test_burst_sparse;
    // R23-05/06/09: sparse teeth_8_2/16_2/burst_16_400/lateteeth_70_8/blocks_64_100 +
    // earlyteeth_70_16/70_64 complete via k-way merge (hits == 1, aborts == 0).
    {
        let gen_teeth_sparse = |t: usize, run_stride: usize, n: usize| -> Vec<(u128, u128)> {
            let per = n / t;
            let mut v = Vec::with_capacity(per * t);
            for r in 0..t {
                for lvl in 0..per {
                    let grp = lvl / run_stride;
                    let off = lvl % run_stride;
                    let idx = (grp * t + r) * run_stride + off;
                    let m = 100 + (idx as u128) * 10;
                    v.push((m, m));
                }
            }
            v
        };
        let gen_earlyteeth = |pct: usize, t: usize, n: usize| -> Vec<(u128, u128)> {
            let teeth_total = (n * (100 - pct)) / 100;
            let per = teeth_total / t;
            let mut v = Vec::with_capacity(n);
            for r in 0..t {
                for lvl in 0..per {
                    let m = 100 + (lvl * t + r) as u128;
                    v.push((m, m));
                }
            }
            for i in (per * t)..n {
                let m = 100 + (i as u128);
                v.push((m, m));
            }
            v
        };
        let gen_lateteeth_sparse = |pct: usize, t: usize, n: usize| -> Vec<(u128, u128)> {
            let prefix_len = (n * pct) / 100;
            let per = (n - prefix_len) / t;
            let mut v = Vec::with_capacity(n);
            for i in 0..prefix_len {
                let m = 100 + (i as u128) * 10;
                v.push((m, m));
            }
            for r in 0..t {
                for lvl in 0..per {
                    let m = 100 + ((prefix_len + lvl * t + r) as u128) * 10;
                    v.push((m, m));
                }
            }
            v
        };
        let gen_blocks_sparse = |k: usize, ov: usize, n: usize| -> Vec<(u128, u128)> {
            let per = n / k;
            let mut v = Vec::with_capacity(per * k);
            for blk in 0..k {
                let base = blk * (per - ov);
                for j in 0..per {
                    let m = 100 + (((base + j) * k + blk) as u128) * 10;
                    v.push((m, m));
                }
            }
            v
        };
        check_case("teeth_8_2_sparse", &gen_teeth_sparse(8, 2, d_kway), 1, 0);
        check_case("teeth_16_2_sparse", &gen_teeth_sparse(16, 2, d_kway), 1, 0);
        {
            let (exp_burst_hits, exp_burst_aborts) = if cfg!(debug_assertions) {
                (0_u64, 1_u64)
            } else {
                (1_u64, 0_u64)
            };
            check_case(
                "burst_16_400_sparse",
                &gen_burst_sparse(16, 400, d_kway),
                exp_burst_hits,
                exp_burst_aborts,
            );
        }
        check_case(
            "lateteeth_70_8_sparse",
            &gen_lateteeth_sparse(70, 8, d_kway),
            1,
            0,
        );
        check_case(
            "blocks_64_100_sparse",
            &gen_blocks_sparse(64, 100, d_kway),
            1,
            0,
        );
        check_case("earlyteeth_70_16", &gen_earlyteeth(70, 16, d_kway), 1, 0);
        check_case("earlyteeth_70_64", &gen_earlyteeth(70, 64, d_kway), 1, 0);

        // R24-02 / R25 (#208): disp16 and disp64 across shifts (4, 16, half-run) at
        // d = 1,500, 3,000, 5,120, 8,192 (dense & sparse) must complete via k-way merge.
        let gen_disp = |runs_k: usize, n: usize, shift: usize, step: u128| -> Vec<(u128, u128)> {
            let mut pairs: Vec<(u128, u128)> = (0..n)
                .map(|i| {
                    let s = 100 + (i as u128) * step;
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
        for &d_disp in &[1_500_usize, 3_000, 5_120, 8_192] {
            for runs_k in [16_usize, 64] {
                let half_run = (d_disp / runs_k) / 2;
                for shift in [4_usize, 16, half_run] {
                    for &(kind, step) in &[("dense", 1_u128), ("sparse", 10_u128)] {
                        check_case(
                            &format!("disp{runs_k}_s{shift}_{kind}_d{d_disp}"),
                            &gen_disp(runs_k, d_disp, shift, step),
                            1,
                            0,
                        );
                    }
                }
            }
        }
    }

    // #202 (R26-04): sparse teeth_5_1 and teeth_9_1 must complete via k-way across small/mid d.
    {
        let gen_teeth_sparse = |t: usize, n: usize, step: u128| -> Vec<(u128, u128)> {
            let mut v = Vec::with_capacity(n);
            let base_per = n / t;
            let extra = n % t;
            for r in 0..t {
                let cnt = base_per + usize::from(r < extra);
                for lvl in 0..cnt {
                    let m = 100 + ((lvl * t + r) as u128) * step;
                    v.push((m, m));
                }
            }
            v
        };
        check_case(
            "teeth_5_sparse_dkway",
            &gen_teeth_sparse(5, d_kway, 10),
            1,
            0,
        );
        check_case(
            "teeth_9_sparse_dkway",
            &gen_teeth_sparse(9, d_kway, 10),
            1,
            0,
        );
    }

    #[cfg(not(debug_assertions))]
    {
        let gen_randruns = kway_test_randruns;
        let gen_teeth = kway_test_teeth;
        let gen_burst64_f660 = kway_test_burst64_f660;
        let gen_teeth_exact = |t: usize, n: usize, step: u128| -> Vec<(u128, u128)> {
            let mut v = Vec::with_capacity(n);
            let base_per = n / t;
            let extra = n % t;
            for r in 0..t {
                let cnt = base_per + usize::from(r < extra);
                for lvl in 0..cnt {
                    let m = 100 + ((lvl * t + r) as u128) * step;
                    v.push((m, m));
                }
            }
            v
        };
        // #202 (R26-04): sparse teeth_5_1 & teeth_9_1 complete at d = 131_073 & 200_000,
        // while dense teeth_5..9 and dense teethc8c2 / teethc16c2 abort <= 200_000.
        for &d_mid in &[131_073_usize, 200_000] {
            for &t in &[5_usize, 9] {
                check_case(
                    &format!("teeth_{t}_sparse_d{d_mid}"),
                    &gen_teeth_exact(t, d_mid, 10),
                    1,
                    0,
                );
            }
            for &t in &[5_usize, 7, 8, 9] {
                check_case(
                    &format!("teeth_{t}_dense_d{d_mid}"),
                    &gen_teeth_exact(t, d_mid, 1),
                    0,
                    1,
                );
            }
        }
        for &d_tc in &[100_000_usize, 200_000] {
            for &t in &[8_usize, 16] {
                let base_per = d_tc / t;
                let extra = d_tc % t;
                let mut v = Vec::with_capacity(d_tc);
                for r in 0..t {
                    let cnt = base_per + usize::from(r < extra);
                    for lvl in 0..cnt {
                        let raw = lvl * t + r;
                        let m = 100 + (raw / 2) as u128;
                        let x = 1_000 + u128::from((r * base_per + lvl) as u64);
                        v.push((m, x));
                    }
                }
                check_case(&format!("teethc{t}c2_d{d_tc}"), &v, 0, 1);
            }
        }
        // #202 (R26-04): proportional burst_16_400 (6.4% tail) also completes across 131k..1M.
        for &d_bp in &[131_072_usize, 262_144, 500_000, 1_000_000] {
            let burst_len = (d_bp * 400) / 100_000;
            let burst_sparse = gen_burst_sparse(16, burst_len, d_bp);
            let burst_dense: Vec<(u128, u128)> = burst_sparse
                .iter()
                .map(|&(m, _)| {
                    let v = 100 + (m - 100) / 10;
                    (v, v)
                })
                .collect();
            check_case(
                &format!("burst_16_400_prop_dense_d{d_bp}"),
                &burst_dense,
                1,
                0,
            );
            check_case(
                &format!("burst_16_400_prop_sparse_d{d_bp}"),
                &burst_sparse,
                1,
                0,
            );
        }

        // Large-d (262,144 / 499,999 / 524,288 / 1,000,000) k-way counter pins (R24-05 / R25-04):
        // teeth_t5..t9 & burst_16_400 complete (dense & sparse), while teeth_t16 & burst64_f660 abort.
        for &d_large in &[262_144_usize, 499_999, 524_288, 1_000_000] {
            for &t in &[5_usize, 7, 8, 9] {
                let dense = gen_teeth(t, d_large);
                check_case(&format!("teeth_t{t}_dense_d{d_large}"), &dense, 1, 0);
                let sparse: Vec<(u128, u128)> =
                    dense.into_iter().map(|(m, _)| (m * 10, m * 10)).collect();
                check_case(&format!("teeth_t{t}_sparse_d{d_large}"), &sparse, 1, 0);
            }
            let burst_sparse = gen_burst_sparse(16, 400, d_large);
            let burst_dense: Vec<(u128, u128)> = burst_sparse
                .iter()
                .map(|&(m, _)| {
                    let v = 100 + (m - 100) / 10;
                    (v, v)
                })
                .collect();
            check_case(
                &format!("burst_16_400_dense_d{d_large}"),
                &burst_dense,
                1,
                0,
            );
            check_case(
                &format!("burst_16_400_sparse_d{d_large}"),
                &burst_sparse,
                1,
                0,
            );
            check_case(
                &format!("teeth_t16_d{d_large}"),
                &gen_teeth(16, d_large),
                0,
                1,
            );
            check_case(
                &format!("burst64_f660_d{d_large}"),
                &gen_burst64_f660(d_large),
                0,
                1,
            );
        }
        // R24-07: sparse randruns_8/12/16 and teeth_16_1 must abort across d=1,500..100,000.
        for &d_sparse in &[1_500_usize, 3_000, 10_000, 100_000] {
            for &k in &[8_usize, 12, 16] {
                let sparse_rr: Vec<(u128, u128)> =
                    gen_randruns(k, d_sparse, 0x5241_4E44_u64 ^ (k as u64))
                        .into_iter()
                        .map(|(m, _)| (m * 10, m * 10))
                        .collect();
                check_case(
                    &format!("randruns_{k}_sparse_d{d_sparse}"),
                    &sparse_rr,
                    0,
                    1,
                );
            }
            let sparse_t16: Vec<(u128, u128)> = gen_teeth(16, d_sparse)
                .into_iter()
                .map(|(m, _)| (m * 10, m * 10))
                .collect();
            check_case(&format!("teeth_16_1_sparse_d{d_sparse}"), &sparse_t16, 0, 1);
        }
    }
}

#[allow(clippy::type_complexity)]
pub(super) fn kway_test_prep(
    pairs: &[(u128, u128)],
) -> (
    Vec<MarkPairNode>,
    Vec<u32>,
    Vec<u32>,
    u128,
    u128,
    u128,
    u128,
    bool,
) {
    let n = pairs.len();
    let arena: Vec<MarkPairNode> = pairs
        .iter()
        .map(|&(mark, index)| MarkPairNode {
            mark,
            index,
            count: 1,
            line_idx_and_bf: 0,
            avl_left: EMPTY_NODE,
            avl_right: EMPTY_NODE,
            avl_parent: EMPTY_NODE,
            bucket_prev: EMPTY_NODE,
            bucket_next: EMPTY_NODE,
        })
        .collect();
    let buf: Vec<u32> = (0..u32::try_from(n).unwrap()).collect();
    let mut splits = Vec::new();
    let mut mm = u128::MAX;
    let mut xm = 0_u128;
    let mut mi = u128::MAX;
    let mut xi = 0_u128;
    let mut all_eq = true;
    for i in 0..n {
        let (m, idx) = pairs[i];
        mm = mm.min(m);
        xm = xm.max(m);
        mi = mi.min(idx);
        xi = xi.max(idx);
        all_eq &= m == idx;
        if i > 0 && pairs[i - 1] > pairs[i] {
            splits.push(i as u32);
        }
    }
    (arena, buf, splits, mm, xm, mi, xi, all_eq)
}

#[test]
fn issue250_suffix_abort_state_save_exactness() {
    let _read_guard = unit_perf_read_guard();
    let mut scratch = MaterializeSortScratch::default();
    scratch.ensure_full_reserved();

    let sizes: &[usize] = if cfg!(debug_assertions) {
        &[1_500, 8_192, 20_000]
    } else {
        &[1_500, 8_192, 50_000, 200_000]
    };

    fn verify_stream_avl(
        arena: &[MarkPairNode],
        node_idx: u32,
        expected_parent: u32,
        min_key: Option<(u128, u128)>,
        max_key: Option<(u128, u128)>,
        walked: &mut Vec<(u128, u128)>,
        last_visited: &mut u32,
    ) -> isize {
        let node = &arena[node_idx as usize];
        assert_eq!(node.avl_parent, expected_parent, "avl_parent mismatch");
        let key = (node.mark, node.index);
        if let Some(lo) = min_key {
            assert!(key > lo, "BST violation left: {key:?} <= {lo:?}");
        }
        if let Some(hi) = max_key {
            assert!(key < hi, "BST violation right: {key:?} >= {hi:?}");
        }
        let lh = if node.avl_left != EMPTY_NODE {
            verify_stream_avl(
                arena,
                node.avl_left,
                node_idx,
                min_key,
                Some(key),
                walked,
                last_visited,
            )
        } else {
            0
        };
        walked.push(key);
        *last_visited = node_idx;
        let rh = if node.avl_right != EMPTY_NODE {
            verify_stream_avl(
                arena,
                node.avl_right,
                node_idx,
                Some(key),
                max_key,
                walked,
                last_visited,
            )
        } else {
            0
        };
        let expected_bf = rh - lh;
        assert!(
            (-1..=1).contains(&expected_bf),
            "AVL balance violation at {node_idx}: lh={lh}, rh={rh}"
        );
        assert_eq!(
            i8::try_from(expected_bf).unwrap(),
            node.bf(),
            "AVL bf mismatch at {node_idx}"
        );
        1 + lh.max(rh)
    }

    for &d in sizes {
        let mut cases: Vec<(&str, Vec<(u128, u128)>)> =
            vec![("lateabort_50_32", kway_test_lateabort(50, 32, d))];
        // `lateteeth`: 50% clean prefix followed by 32 interleaved runs sharing marks across
        // teeth (tie-broken by index) so window aborts trigger after prefix emission.
        let prefix_len = d / 2;
        let t = 32_usize;
        let per = (d - prefix_len) / t;
        let mut lateteeth = Vec::with_capacity(prefix_len + per * t);
        for i in 0..prefix_len {
            lateteeth.push((100 + (i as u128), i as u128));
        }
        for r in 0..t {
            for lvl in 0..per {
                let m = 100 + ((prefix_len + lvl * (t / 4)) as u128);
                let idx = (lvl * t + r) as u128;
                lateteeth.push((m, idx));
            }
        }
        cases.push(("lateteeth_tie_50_32", lateteeth));

        for (label, pairs) in cases {
            let (mut arena, mut buf, splits, _mm, xm, mi, xi, all_eq) = kway_test_prep(&pairs);
            let n = buf.len();
            let is_sparse = false;
            let outcome = IncrementalAccountCache::try_link_kway_merge_into_avl(
                &mut arena,
                &mut buf,
                &splits,
                &mut scratch.kway_heap,
                &mut scratch.kway_avl,
                true,
                is_sparse,
            );
            let KWayMergeOutcome::SuffixAbort { rem, sub_min_mark } = outcome else {
                panic!("{label} d={d}: expected SuffixAbort, got different outcome");
            };
            assert!(rem > 0 && rem < n, "{label} d={d}: unexpected rem={rem}");
            let (sub_min_i, sub_max_i) = if all_eq { (sub_min_mark, xm) } else { (mi, xi) };
            IncrementalAccountCache::sample_sort_mark_pairs(
                &mut arena,
                &mut buf[..rem],
                &mut scratch,
                sub_min_mark,
                xm,
                sub_min_i,
                sub_max_i,
                all_eq,
            );
            let (root, top) = scratch.kway_avl.finish_slice_raw(&mut arena, &buf[..rem]);
            assert_ne!(root, EMPTY_NODE, "{label} d={d}: empty AVL root");
            let mut walked = Vec::with_capacity(n);
            let mut last_visited = EMPTY_NODE;
            verify_stream_avl(
                &arena,
                root,
                EMPTY_NODE,
                None,
                None,
                &mut walked,
                &mut last_visited,
            );
            assert_eq!(last_visited, top, "{label} d={d}: top node mismatch");
            let mut expected = pairs.clone();
            expected.sort_unstable();
            assert_eq!(walked, expected, "{label} d={d}: AVL order mismatch");
        }
    }
}
