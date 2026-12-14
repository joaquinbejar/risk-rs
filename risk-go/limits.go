package risk

/*
#cgo pkg-config: risk_ffi
#include <stdlib.h>
#include "risk.h"
#include "risk_go_shims.h"
*/
import "C"

import "fmt"

// ---- TokenBucket ----

type tokenBucketState struct {
	ptr       *C.risk_token_bucket_t
	errDetail *C.risk_error_detail_t
	closed    bool
}

// TokenBucket is a copy-safe wrapper around risk_token_bucket_t.
type TokenBucket struct {
	state *tokenBucketState
}

// NewTokenBucket creates a scaled token bucket rate limiter.
func NewTokenBucket(capacity, ratePerSec, initialTsNs uint64, exemptCancels bool) (*TokenBucket, error) {
	if err := ensureABIVersion(); err != nil {
		return nil, err
	}
	res := C.risk_go_token_bucket_create(
		C.uint64_t(capacity), C.uint64_t(ratePerSec), C.uint64_t(initialTsNs), boolToU8(exemptCancels),
	)
	if res.status != C.RISK_STATUS_OK {
		return nil, errorFromDetail("NewTokenBucket", res.status, &res.err_detail)
	}
	errDetail, err := allocErrDetail()
	if err != nil {
		C.risk_token_bucket_destroy(res.ptr)
		return nil, err
	}
	return &TokenBucket{
		state: &tokenBucketState{
			ptr:       res.ptr,
			errDetail: errDetail,
		},
	}, nil
}

// Close destroys the TokenBucket handle idempotently.
func (b *TokenBucket) Close() error {
	if b == nil || b.state == nil || b.state.closed {
		return nil
	}
	C.risk_token_bucket_destroy(b.state.ptr)
	freeErrDetail(b.state.errDetail)
	b.state.ptr = nil
	b.state.errDetail = nil
	b.state.closed = true
	return nil
}

func (b *TokenBucket) activeState() (*tokenBucketState, error) {
	if b == nil || b.state == nil || b.state.closed || b.state.ptr == nil {
		return nil, ErrClosed
	}
	return b.state, nil
}

// Refill refills scaled tokens deterministically up to nowNs.
func (b *TokenBucket) Refill(nowNs uint64) error {
	s, err := b.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_token_bucket_refill(s.ptr, C.uint64_t(nowNs), s.errDetail)
	return errorFromDetail("TokenBucket.Refill", st, s.errDetail)
}

// TryConsume attempts to consume cost tokens at nowNs.
func (b *TokenBucket) TryConsume(nowNs, cost uint64, isCancel bool) (bool, error) {
	s, err := b.activeState()
	if err != nil {
		return false, err
	}
	res := C.risk_go_token_bucket_try_consume(
		s.ptr, C.uint64_t(nowNs), C.uint64_t(cost), boolToU8(isCancel), s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return false, errorFromDetail("TokenBucket.TryConsume", res.status, s.errDetail)
	}
	return res.value != 0, nil
}

// ScaledTokens returns the current scaled token balance (10^-9 token units).
func (b *TokenBucket) ScaledTokens() (U128, error) {
	s, err := b.activeState()
	if err != nil {
		return U128{}, err
	}
	res := C.risk_go_token_bucket_scaled_tokens(s.ptr, s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return U128{}, errorFromDetail("TokenBucket.ScaledTokens", res.status, s.errDetail)
	}
	return fromCU128(res.value), nil
}

// WholeTokens returns the whole integer available tokens (floor).
func (b *TokenBucket) WholeTokens() (uint64, error) {
	s, err := b.activeState()
	if err != nil {
		return 0, err
	}
	res := C.risk_go_token_bucket_whole_tokens(s.ptr, s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return 0, errorFromDetail("TokenBucket.WholeTokens", res.status, s.errDetail)
	}
	return uint64(res.value), nil
}

// ---- RingWindow ----

type ringWindowState struct {
	ptr       *C.risk_ring_window_t
	errDetail *C.risk_error_detail_t
	closed    bool
}

// RingWindow is a copy-safe wrapper around risk_ring_window_t.
type RingWindow struct {
	state *ringWindowState
}

// NewRingWindow creates an exact ring-buffer sliding window rate limiter.
func NewRingWindow(maxCommands int, windowNs uint64, exemptCancels bool) (*RingWindow, error) {
	if err := ensureABIVersion(); err != nil {
		return nil, err
	}
	if maxCommands < 0 {
		return nil, fmt.Errorf("%w: negative maxCommands %d", ErrInvalidConfig, maxCommands)
	}
	res := C.risk_go_ring_window_create(
		C.uintptr_t(maxCommands), C.uint64_t(windowNs), boolToU8(exemptCancels),
	)
	if res.status != C.RISK_STATUS_OK {
		return nil, errorFromDetail("NewRingWindow", res.status, &res.err_detail)
	}
	errDetail, err := allocErrDetail()
	if err != nil {
		C.risk_ring_window_destroy(res.ptr)
		return nil, err
	}
	return &RingWindow{
		state: &ringWindowState{
			ptr:       res.ptr,
			errDetail: errDetail,
		},
	}, nil
}

// Close destroys the RingWindow handle idempotently.
func (w *RingWindow) Close() error {
	if w == nil || w.state == nil || w.state.closed {
		return nil
	}
	C.risk_ring_window_destroy(w.state.ptr)
	freeErrDetail(w.state.errDetail)
	w.state.ptr = nil
	w.state.errDetail = nil
	w.state.closed = true
	return nil
}

func (w *RingWindow) activeState() (*ringWindowState, error) {
	if w == nil || w.state == nil || w.state.closed || w.state.ptr == nil {
		return nil, ErrClosed
	}
	return w.state, nil
}

// Check evaluates whether a command at nowNs is permitted and records it if allowed.
func (w *RingWindow) Check(nowNs uint64, isCancel bool) (bool, error) {
	s, err := w.activeState()
	if err != nil {
		return false, err
	}
	res := C.risk_go_ring_window_check_and_record(
		s.ptr, C.uint64_t(nowNs), boolToU8(isCancel), s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return false, errorFromDetail("RingWindow.Check", res.status, s.errDetail)
	}
	return res.value != 0, nil
}

// CheckAndRecord is an alias for Check matching the C ABI symbol name.
func (w *RingWindow) CheckAndRecord(nowNs uint64, isCancel bool) (bool, error) {
	return w.Check(nowNs, isCancel)
}

// CurrentCount returns the number of commands currently inside the active sliding window.
func (w *RingWindow) CurrentCount() (int, error) {
	s, err := w.activeState()
	if err != nil {
		return 0, err
	}
	res := C.risk_go_ring_window_current_count(s.ptr, s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return 0, errorFromDetail("RingWindow.CurrentCount", res.status, s.errDetail)
	}
	return int(res.value), nil
}

// ---- BucketedWindow ----

type bucketedWindowState struct {
	ptr       *C.risk_bucketed_window_t
	errDetail *C.risk_error_detail_t
	closed    bool
}

// BucketedWindow is a copy-safe wrapper around risk_bucketed_window_t.
type BucketedWindow struct {
	state *bucketedWindowState
}

// NewBucketedWindow creates a fixed-bucket sliding window rate limiter.
func NewBucketedWindow(maxCommands, windowNs uint64, numBuckets int, exemptCancels bool) (*BucketedWindow, error) {
	if err := ensureABIVersion(); err != nil {
		return nil, err
	}
	if numBuckets < 0 {
		return nil, fmt.Errorf("%w: negative numBuckets %d", ErrInvalidConfig, numBuckets)
	}
	res := C.risk_go_bucketed_window_create(
		C.uint64_t(maxCommands), C.uint64_t(windowNs), C.uintptr_t(numBuckets), boolToU8(exemptCancels),
	)
	if res.status != C.RISK_STATUS_OK {
		return nil, errorFromDetail("NewBucketedWindow", res.status, &res.err_detail)
	}
	errDetail, err := allocErrDetail()
	if err != nil {
		C.risk_bucketed_window_destroy(res.ptr)
		return nil, err
	}
	return &BucketedWindow{
		state: &bucketedWindowState{
			ptr:       res.ptr,
			errDetail: errDetail,
		},
	}, nil
}

// Close destroys the BucketedWindow handle idempotently.
func (w *BucketedWindow) Close() error {
	if w == nil || w.state == nil || w.state.closed {
		return nil
	}
	C.risk_bucketed_window_destroy(w.state.ptr)
	freeErrDetail(w.state.errDetail)
	w.state.ptr = nil
	w.state.errDetail = nil
	w.state.closed = true
	return nil
}

func (w *BucketedWindow) activeState() (*bucketedWindowState, error) {
	if w == nil || w.state == nil || w.state.closed || w.state.ptr == nil {
		return nil, ErrClosed
	}
	return w.state, nil
}

// Check evaluates whether a command at nowNs is permitted and records it if allowed.
func (w *BucketedWindow) Check(nowNs uint64, isCancel bool) (bool, error) {
	s, err := w.activeState()
	if err != nil {
		return false, err
	}
	res := C.risk_go_bucketed_window_check_and_record(
		s.ptr, C.uint64_t(nowNs), boolToU8(isCancel), s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return false, errorFromDetail("BucketedWindow.Check", res.status, s.errDetail)
	}
	return res.value != 0, nil
}

// CheckAndRecord is an alias for Check matching the C ABI symbol name.
func (w *BucketedWindow) CheckAndRecord(nowNs uint64, isCancel bool) (bool, error) {
	return w.Check(nowNs, isCancel)
}

// ---- BorrowTracker ----

type borrowTrackerState struct {
	ptr       *C.risk_borrow_tracker_t
	errDetail *C.risk_error_detail_t
	closed    bool
}

// BorrowTracker is a copy-safe wrapper around risk_borrow_tracker_t.
type BorrowTracker struct {
	state *borrowTrackerState
}

// NewBorrowTracker creates an empty BorrowTracker.
func NewBorrowTracker() (*BorrowTracker, error) {
	if err := ensureABIVersion(); err != nil {
		return nil, err
	}
	res := C.risk_go_borrow_tracker_create()
	if res.status != C.RISK_STATUS_OK {
		return nil, errorFromDetail("NewBorrowTracker", res.status, &res.err_detail)
	}
	errDetail, err := allocErrDetail()
	if err != nil {
		C.risk_borrow_tracker_destroy(res.ptr)
		return nil, err
	}
	return &BorrowTracker{
		state: &borrowTrackerState{
			ptr:       res.ptr,
			errDetail: errDetail,
		},
	}, nil
}

// Close destroys the BorrowTracker handle idempotently.
func (b *BorrowTracker) Close() error {
	if b == nil || b.state == nil || b.state.closed {
		return nil
	}
	C.risk_borrow_tracker_destroy(b.state.ptr)
	freeErrDetail(b.state.errDetail)
	b.state.ptr = nil
	b.state.errDetail = nil
	b.state.closed = true
	return nil
}

func (b *BorrowTracker) activeState() (*borrowTrackerState, error) {
	if b == nil || b.state == nil || b.state.closed || b.state.ptr == nil {
		return nil, ErrClosed
	}
	return b.state, nil
}

// SetAllocatedBorrow sets located borrow capacity in integer lots for (accountID, assetID).
func (b *BorrowTracker) SetAllocatedBorrow(accountID, assetID, qty uint64) error {
	s, err := b.activeState()
	if err != nil {
		return err
	}
	st := C.risk_go_borrow_tracker_set_allocated_borrow(
		s.ptr, C.uint64_t(accountID), C.uint64_t(assetID), C.uint64_t(qty), s.errDetail,
	)
	return errorFromDetail("BorrowTracker.SetAllocatedBorrow", st, s.errDetail)
}

// AllocatedBorrow reads current allocated borrow capacity for (accountID, assetID).
func (b *BorrowTracker) AllocatedBorrow(accountID, assetID uint64) (uint64, error) {
	s, err := b.activeState()
	if err != nil {
		return 0, err
	}
	res := C.risk_go_borrow_tracker_allocated_borrow(
		s.ptr, C.uint64_t(accountID), C.uint64_t(assetID), s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return 0, errorFromDetail("BorrowTracker.AllocatedBorrow", res.status, s.errDetail)
	}
	return uint64(res.value), nil
}

// CheckShortLocate verifies that a short sell stays within allocated borrow.
func (b *BorrowTracker) CheckShortLocate(
	accountID, assetID uint64,
	currentPosition I128,
	restingShortSells, sellQty uint64,
) (Verdict, error) {
	s, err := b.activeState()
	if err != nil {
		return Verdict{}, err
	}
	res := C.risk_go_borrow_tracker_check_short_locate(
		s.ptr,
		C.uint64_t(accountID),
		C.uint64_t(assetID),
		toCI128(currentPosition),
		C.uint64_t(restingShortSells),
		C.uint64_t(sellQty),
		s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return Verdict{}, errorFromDetail("BorrowTracker.CheckShortLocate", res.status, s.errDetail)
	}
	return verdictFromC(res.verdict), nil
}

// ---- LuldBreaker ----

type luldBreakerState struct {
	ptr       *C.risk_luld_breaker_t
	errDetail *C.risk_error_detail_t
	closed    bool
}

// LuldBreaker is a copy-safe wrapper around risk_luld_breaker_t.
type LuldBreaker struct {
	state *luldBreakerState
}

// NewLuldBreaker creates a LULD circuit breaker anchored at initialPriceTicks at nowNs.
func NewLuldBreaker(
	thresholdBps uint32,
	windowNs, cooldownNs uint64,
	initialPriceTicks U128,
	nowNs uint64,
) (*LuldBreaker, error) {
	if err := ensureABIVersion(); err != nil {
		return nil, err
	}
	res := C.risk_go_luld_breaker_create(
		C.uint32_t(thresholdBps),
		C.uint64_t(windowNs),
		C.uint64_t(cooldownNs),
		toCU128(initialPriceTicks),
		C.uint64_t(nowNs),
	)
	if res.status != C.RISK_STATUS_OK {
		return nil, errorFromDetail("NewLuldBreaker", res.status, &res.err_detail)
	}
	errDetail, err := allocErrDetail()
	if err != nil {
		C.risk_luld_breaker_destroy(res.ptr)
		return nil, err
	}
	return &LuldBreaker{
		state: &luldBreakerState{
			ptr:       res.ptr,
			errDetail: errDetail,
		},
	}, nil
}

// Close destroys the LuldBreaker handle idempotently.
func (l *LuldBreaker) Close() error {
	if l == nil || l.state == nil || l.state.closed {
		return nil
	}
	C.risk_luld_breaker_destroy(l.state.ptr)
	freeErrDetail(l.state.errDetail)
	l.state.ptr = nil
	l.state.errDetail = nil
	l.state.closed = true
	return nil
}

func (l *LuldBreaker) activeState() (*luldBreakerState, error) {
	if l == nil || l.state == nil || l.state.closed || l.state.ptr == nil {
		return nil, ErrClosed
	}
	return l.state, nil
}

// IsHalted reports whether the breaker is inside a cooldown halt at nowNs.
func (l *LuldBreaker) IsHalted(nowNs uint64) (bool, error) {
	s, err := l.activeState()
	if err != nil {
		return false, err
	}
	res := C.risk_go_luld_breaker_is_halted(s.ptr, C.uint64_t(nowNs), s.errDetail)
	if res.status != C.RISK_STATUS_OK {
		return false, errorFromDetail("LuldBreaker.IsHalted", res.status, s.errDetail)
	}
	return res.value != 0, nil
}

// ObservePrice evaluates a new reference price tick, updating the rolling anchor or tripping cooldown.
func (l *LuldBreaker) ObservePrice(priceTicks U128, nowNs uint64) (Verdict, error) {
	s, err := l.activeState()
	if err != nil {
		return Verdict{}, err
	}
	res := C.risk_go_luld_breaker_observe_price(
		s.ptr, toCU128(priceTicks), C.uint64_t(nowNs), s.errDetail,
	)
	if res.status != C.RISK_STATUS_OK {
		return Verdict{}, errorFromDetail("LuldBreaker.ObservePrice", res.status, s.errDetail)
	}
	return verdictFromC(res.verdict), nil
}
