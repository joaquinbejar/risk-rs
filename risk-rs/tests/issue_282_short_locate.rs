//! Short locate check with resting short sells while the position stays long (#282).

use risk_rs::{AccountId, AssetId, BorrowTracker, RejectReason};

const ACCOUNT: AccountId = AccountId(1);
const ASSET: AssetId = AssetId(1);

fn tracker(borrow: u64) -> BorrowTracker {
    let mut tracker = BorrowTracker::new();
    tracker.set_allocated_borrow(ACCOUNT, ASSET, borrow);
    tracker
}

#[test]
fn resting_short_sells_need_borrow_while_the_position_stays_long() {
    assert_eq!(
        BorrowTracker::new().check_short_locate(ACCOUNT, ASSET, 10, 20, 5),
        Err(RejectReason::ShortLocateInsufficient)
    );
    assert_eq!(
        tracker(19).check_short_locate(ACCOUNT, ASSET, 10, 20, 5),
        Err(RejectReason::ShortLocateInsufficient)
    );
    assert_eq!(
        tracker(20).check_short_locate(ACCOUNT, ASSET, 10, 20, 5),
        Ok(())
    );
    // The position ends exactly flat.
    assert_eq!(
        tracker(0).check_short_locate(ACCOUNT, ASSET, 5, 1, 5),
        Err(RejectReason::ShortLocateInsufficient)
    );
}

#[test]
fn a_long_sale_without_resting_short_sells_needs_no_borrow() {
    for qty in [0, 5, 10] {
        assert_eq!(
            BorrowTracker::new().check_short_locate(ACCOUNT, ASSET, 10, 0, qty),
            Ok(())
        );
    }
    assert_eq!(
        BorrowTracker::new().check_short_locate(ACCOUNT, ASSET, 10, 0, 11),
        Err(RejectReason::ShortLocateInsufficient)
    );
}

#[test]
fn the_check_matches_the_documented_formula() {
    for borrow in 0..8_u64 {
        let tracker = tracker(borrow);
        for position in -6..=6_i128 {
            for resting in 0..6_u64 {
                for qty in 0..8_u64 {
                    let needed = (i128::from(qty) - position).max(0) + i128::from(resting);
                    assert_eq!(
                        tracker
                            .check_short_locate(ACCOUNT, ASSET, position, resting, qty)
                            .is_ok(),
                        needed <= i128::from(borrow),
                        "borrow {borrow}, position {position}, resting {resting}, qty {qty}"
                    );
                }
            }
        }
    }
}
