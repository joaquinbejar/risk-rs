#ifndef RISK_HPP
#define RISK_HPP

#include <cassert>
#include <cstddef>
#include <cstdint>
#include <cstring>
#include <memory>
#include <new>
#include <type_traits>
#include <utility>

#include "risk.h"

namespace risk {

// ---- ABI layout assertions matching risk.h ----
static_assert(sizeof(::risk_u128_t) == 16 && alignof(::risk_u128_t) == 8, "risk_u128_t layout");
static_assert(sizeof(::risk_i128_t) == 16 && alignof(::risk_i128_t) == 8, "risk_i128_t layout");
static_assert(sizeof(::risk_hold_token_t) == 16 && alignof(::risk_hold_token_t) == 8,
              "risk_hold_token_t layout");
static_assert(sizeof(::risk_replay_token_t) == 24 && alignof(::risk_replay_token_t) == 8,
              "risk_replay_token_t layout");
static_assert(sizeof(::risk_monitor_actions_t) == 104 && alignof(::risk_monitor_actions_t) == 8,
              "risk_monitor_actions_t layout");
static_assert(sizeof(::risk_error_detail_t) == 304 && alignof(::risk_error_detail_t) == 8,
              "risk_error_detail_t layout");

/// Returns the linked C ABI version descriptor.
[[nodiscard]] inline ::risk_abi_version_t abi_version() noexcept {
    return ::risk_abi_version();
}

/// Returns the static NUL-terminated crate version string.
[[nodiscard]] inline const char *crate_version() noexcept {
    return ::risk_crate_version();
}

/// Portable unsigned 128-bit integer (`lo + hi * 2^64`).
struct U128 final {
    uint64_t lo{0};
    uint64_t hi{0};

    constexpr U128() noexcept = default;
    constexpr U128(uint64_t lo_val, uint64_t hi_val) noexcept : lo(lo_val), hi(hi_val) {}

    [[nodiscard]] static constexpr U128 from_u64(uint64_t v) noexcept { return U128{v, 0u}; }

    [[nodiscard]] static constexpr U128 from_raw(::risk_u128_t raw) noexcept {
        return U128{raw.lo, raw.hi};
    }

    [[nodiscard]] constexpr ::risk_u128_t raw() const noexcept { return ::risk_u128_t{lo, hi}; }

    [[nodiscard]] constexpr bool operator==(const U128 &other) const noexcept {
        return lo == other.lo && hi == other.hi;
    }

    [[nodiscard]] constexpr bool operator!=(const U128 &other) const noexcept {
        return !(*this == other);
    }
};

/// Portable two's-complement signed 128-bit integer (`lo + hi * 2^64`).
struct I128 final {
    uint64_t lo{0};
    int64_t hi{0};

    constexpr I128() noexcept = default;
    constexpr I128(uint64_t lo_val, int64_t hi_val) noexcept : lo(lo_val), hi(hi_val) {}

    [[nodiscard]] static constexpr I128 from_i64(int64_t v) noexcept {
        return I128{static_cast<uint64_t>(v), v < 0 ? int64_t{-1} : int64_t{0}};
    }

    [[nodiscard]] static constexpr I128 from_u64(uint64_t v) noexcept {
        return I128{v, int64_t{0}};
    }

    [[nodiscard]] static constexpr I128 from_raw(::risk_i128_t raw) noexcept {
        return I128{raw.lo, raw.hi};
    }

    /// Safe unsigned-limb addition (wrapping on 128-bit overflow; no signed shift UB).
    [[nodiscard]] constexpr I128 wrapping_add(const I128 &rhs) const noexcept {
        const uint64_t sum_lo = lo + rhs.lo;
        const uint64_t carry = (sum_lo < lo) ? 1ULL : 0ULL;
        const uint64_t hi_u =
            static_cast<uint64_t>(hi) + static_cast<uint64_t>(rhs.hi) + carry;
        return I128{sum_lo, static_cast<int64_t>(hi_u)};
    }

    /// Safe two's-complement negation via unsigned bitwise inversion + 1.
    [[nodiscard]] constexpr I128 wrapping_neg() const noexcept {
        const uint64_t inv_lo = ~lo;
        const uint64_t inv_hi = ~static_cast<uint64_t>(hi);
        const uint64_t neg_lo = inv_lo + 1ULL;
        const uint64_t carry = (neg_lo == 0ULL) ? 1ULL : 0ULL;
        const uint64_t neg_hi = inv_hi + carry;
        return I128{neg_lo, static_cast<int64_t>(neg_hi)};
    }

    [[nodiscard]] constexpr ::risk_i128_t raw() const noexcept { return ::risk_i128_t{lo, hi}; }

    [[nodiscard]] constexpr bool is_negative() const noexcept { return hi < 0; }

    [[nodiscard]] constexpr bool operator==(const I128 &other) const noexcept {
        return lo == other.lo && hi == other.hi;
    }

    [[nodiscard]] constexpr bool operator!=(const I128 &other) const noexcept {
        return !(*this == other);
    }
};

/// Lightweight status wrapper around `risk_status_t` (no exceptions, no heap allocation).
class Status final {
public:
    constexpr Status() noexcept = default;
    constexpr explicit Status(::risk_status_t code) noexcept : code_(code) {}

    [[nodiscard]] static constexpr Status ok() noexcept { return Status{RISK_STATUS_OK}; }

    [[nodiscard]] constexpr bool is_ok() const noexcept { return code_ == RISK_STATUS_OK; }
    [[nodiscard]] constexpr explicit operator bool() const noexcept { return is_ok(); }
    [[nodiscard]] constexpr ::risk_status_t code() const noexcept { return code_; }

    [[nodiscard]] const char *name() const noexcept { return ::risk_status_str(code_); }

    [[nodiscard]] constexpr bool operator==(const Status &other) const noexcept {
        return code_ == other.code_;
    }

    [[nodiscard]] constexpr bool operator!=(const Status &other) const noexcept {
        return code_ != other.code_;
    }

private:
    ::risk_status_t code_{RISK_STATUS_OK};
};

/// Captures the calling thread's last typed error detail.
[[nodiscard]] inline Status last_error_detail(::risk_error_detail_t &out) noexcept {
    std::memset(&out, 0, sizeof(out));
    out.struct_size = static_cast<uint32_t>(sizeof(out));
    return Status{::risk_last_error_detail(&out)};
}

/// Returns the calling thread's last error message (valid until next `risk_*` call on thread).
[[nodiscard]] inline const char *last_error_message() noexcept {
    return ::risk_last_error_message();
}

/// C++20 `-fno-exceptions -fno-rtti` Result type holding either `T` or an error `Status`.
template <typename T>
class Result final {
public:
    Result(T value) noexcept(std::is_nothrow_move_constructible_v<T>)
        : status_(Status::ok()), has_val_(true) {
        new (&storage_) T(std::move(value));
    }

    Result(Status err) noexcept : status_(err), has_val_(false) {}

    Result(const Result &) = delete;
    Result &operator=(const Result &) = delete;

    Result(Result &&other) noexcept(std::is_nothrow_move_constructible_v<T>)
        : status_(other.status_), has_val_(other.has_val_) {
        if (has_val_) {
            new (&storage_) T(std::move(*other.ptr()));
        }
    }

    Result &operator=(Result &&other) noexcept(std::is_nothrow_move_constructible_v<T>) {
        if (this != &other) {
            destroy();
            status_ = other.status_;
            has_val_ = other.has_val_;
            if (has_val_) {
                new (&storage_) T(std::move(*other.ptr()));
            }
        }
        return *this;
    }

    ~Result() noexcept { destroy(); }

    [[nodiscard]] bool has_value() const noexcept { return has_val_; }
    [[nodiscard]] explicit operator bool() const noexcept { return has_val_; }
    [[nodiscard]] Status status() const noexcept { return status_; }

    [[nodiscard]] T &value() & noexcept {
        assert(has_val_);
        return *ptr();
    }
    [[nodiscard]] const T &value() const & noexcept {
        assert(has_val_);
        return *ptr();
    }
    [[nodiscard]] T &&value() && noexcept {
        assert(has_val_);
        return std::move(*ptr());
    }

private:
    T *ptr() noexcept {
        assert(has_val_);
        return std::launder(reinterpret_cast<T *>(&storage_));
    }
    const T *ptr() const noexcept {
        assert(has_val_);
        return std::launder(reinterpret_cast<const T *>(&storage_));
    }

    void destroy() noexcept {
        if (has_val_) {
            ptr()->~T();
            has_val_ = false;
        }
    }

    alignas(T) unsigned char storage_[sizeof(T)]{};
    Status status_;
    bool has_val_;
};

/// Returns a zero-initialized struct `S` with `struct_size` set to `sizeof(S)`.
template <typename S>
[[nodiscard]] inline S make_sized() noexcept {
    S s{};
    s.struct_size = static_cast<uint32_t>(sizeof(S));
    return s;
}

/// Makes `source` answer for `min_liquidation_distance_bps` in every call that gets `snapshot`.
///
/// `source` is called as
/// `risk_liquidation_answer_t(const risk_liquidation_query_t &, risk_u128_t &out_price_ticks)`. It
/// must be `noexcept`, outlive those calls and not use the gate that is evaluating.
template <typename Source>
inline void set_liquidation_source(::risk_account_snapshot_t &snapshot, Source &source) noexcept {
    static_assert(
        std::is_nothrow_invocable_r<::risk_liquidation_answer_t, Source &,
                                    const ::risk_liquidation_query_t &, ::risk_u128_t &>::value,
        "the liquidation price source must be a noexcept callable");
    snapshot.liquidation_price = [](void *user_data, const ::risk_liquidation_query_t *query,
                                    ::risk_u128_t *out_price_ticks)
        -> ::risk_liquidation_answer_t {
        return (*static_cast<Source *>(user_data))(*query, *out_price_ticks);
    };
    snapshot.liquidation_user_data =
        const_cast<void *>(static_cast<const void *>(std::addressof(source)));
}

/// Move-only RAII wrapper over `risk_pre_trade_gate_t*`.
class PreTradeGate final {
public:
    PreTradeGate() noexcept = default;
    explicit PreTradeGate(::risk_pre_trade_gate_t *ptr) noexcept : ptr_(ptr) {}
    ~PreTradeGate() noexcept { reset(); }

    PreTradeGate(const PreTradeGate &) = delete;
    PreTradeGate &operator=(const PreTradeGate &) = delete;

    PreTradeGate(PreTradeGate &&other) noexcept : ptr_(std::exchange(other.ptr_, nullptr)) {}
    PreTradeGate &operator=(PreTradeGate &&other) noexcept {
        if (this != &other) {
            reset();
            ptr_ = std::exchange(other.ptr_, nullptr);
        }
        return *this;
    }

    [[nodiscard]] static Result<PreTradeGate> create() noexcept {
        ::risk_pre_trade_gate_t *raw = nullptr;
        const ::risk_status_t st = ::risk_pre_trade_gate_create(&raw);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return PreTradeGate{raw};
    }

    void reset(::risk_pre_trade_gate_t *ptr = nullptr) noexcept {
        if (ptr_ != nullptr) {
            ::risk_pre_trade_gate_destroy(ptr_);
        }
        ptr_ = ptr;
    }

    [[nodiscard]] Status set_global_mode(::risk_kill_switch_mode_t mode) noexcept {
        return Status{::risk_pre_trade_gate_set_global_mode(ptr_, mode)};
    }

    [[nodiscard]] Result<::risk_kill_switch_mode_t> global_mode() const noexcept {
        ::risk_kill_switch_mode_t out{};
        const ::risk_status_t st = ::risk_pre_trade_gate_global_mode(ptr_, &out);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return out;
    }

    [[nodiscard]] Status set_instrument_mode(uint64_t instrument_id,
                                             ::risk_kill_switch_mode_t mode) noexcept {
        return Status{::risk_pre_trade_gate_set_instrument_mode(ptr_, instrument_id, mode)};
    }

    [[nodiscard]] Status set_limits(uint64_t instrument_id,
                                    const ::risk_order_limits_t &limits) noexcept {
        return Status{::risk_pre_trade_gate_set_limits(ptr_, instrument_id, &limits)};
    }

    [[nodiscard]] Result<::risk_verdict_t> evaluate(
        const ::risk_order_check_input_t &input) const noexcept {
        auto verdict = make_sized<::risk_verdict_t>();
        const ::risk_status_t st = ::risk_pre_trade_gate_evaluate(ptr_, &input, &verdict);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return verdict;
    }

    [[nodiscard]] ::risk_pre_trade_gate_t *get() noexcept { return ptr_; }
    [[nodiscard]] const ::risk_pre_trade_gate_t *get() const noexcept { return ptr_; }
    [[nodiscard]] explicit operator bool() const noexcept { return ptr_ != nullptr; }

private:
    ::risk_pre_trade_gate_t *ptr_{nullptr};
};

/// Move-only RAII wrapper over `risk_hierarchical_gate_t*`.
class HierarchicalGate final {
public:
    HierarchicalGate() noexcept = default;
    explicit HierarchicalGate(::risk_hierarchical_gate_t *ptr) noexcept : ptr_(ptr) {}
    ~HierarchicalGate() noexcept { reset(); }

    HierarchicalGate(const HierarchicalGate &) = delete;
    HierarchicalGate &operator=(const HierarchicalGate &) = delete;

    HierarchicalGate(HierarchicalGate &&other) noexcept
        : ptr_(std::exchange(other.ptr_, nullptr)) {}
    HierarchicalGate &operator=(HierarchicalGate &&other) noexcept {
        if (this != &other) {
            reset();
            ptr_ = std::exchange(other.ptr_, nullptr);
        }
        return *this;
    }

    [[nodiscard]] static Result<HierarchicalGate> create() noexcept {
        ::risk_hierarchical_gate_t *raw = nullptr;
        const ::risk_status_t st = ::risk_hierarchical_gate_create(&raw);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return HierarchicalGate{raw};
    }

    void reset(::risk_hierarchical_gate_t *ptr = nullptr) noexcept {
        if (ptr_ != nullptr) {
            ::risk_hierarchical_gate_destroy(ptr_);
        }
        ptr_ = ptr;
    }

    [[nodiscard]] Status set_mode(::risk_scope_key_t scope,
                                  ::risk_kill_switch_mode_t mode) noexcept {
        return Status{::risk_hierarchical_gate_set_mode(ptr_, scope, mode)};
    }

    [[nodiscard]] Status set_reduce_only_cause(uint64_t instrument_id,
                                               ::risk_reduce_only_cause_t cause,
                                               bool active) noexcept {
        return Status{::risk_hierarchical_gate_set_reduce_only_cause(ptr_, instrument_id, cause,
                                                   static_cast<uint8_t>(active))};
    }

    /// From `expires_at_ns` on the market is in reduce-only.
    [[nodiscard]] Status set_market_rules_expiry(uint64_t instrument_id,
                                                 uint64_t expires_at_ns) noexcept {
        return Status{::risk_hierarchical_gate_set_market_rules_expiry(ptr_, instrument_id, 1, expires_at_ns)};
    }

    [[nodiscard]] Status clear_market_rules_expiry(uint64_t instrument_id) noexcept {
        return Status{::risk_hierarchical_gate_set_market_rules_expiry(ptr_, instrument_id, 0, 0)};
    }

    /// OR of every `RISK_REDUCE_ONLY_CAUSE_*` active at `now_ns`.
    [[nodiscard]] Result<::risk_reduce_only_cause_t> reduce_only_causes(
        uint64_t instrument_id, uint64_t now_ns) const noexcept {
        ::risk_reduce_only_cause_t causes = 0;
        const ::risk_status_t st =
            ::risk_hierarchical_gate_reduce_only_causes(ptr_, instrument_id, now_ns, &causes);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return causes;
    }

    [[nodiscard]] Status set_limits(::risk_scope_key_t scope,
                                    const ::risk_scope_limits_t &limits) noexcept {
        return Status{::risk_hierarchical_gate_set_limits(ptr_, scope, &limits)};
    }

    [[nodiscard]] Result<::risk_verdict_t> evaluate(
        const ::risk_context_t &ctx,
        const ::risk_new_order_input_t &order,
        I128 current_instrument_position,
        uint64_t resting_reducing,
        const ::risk_scope_exposure_t *scope_exposures,
        size_t scope_exposures_len,
        const ::risk_reference_quote_t *quote_opt,
        uint64_t now_ns) noexcept {
        auto verdict = make_sized<::risk_verdict_t>();
        const ::risk_status_t st = ::risk_hierarchical_gate_evaluate(
            ptr_, &ctx, &order, current_instrument_position.raw(), resting_reducing,
            scope_exposures, scope_exposures_len, quote_opt, now_ns, &verdict);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return verdict;
    }

    [[nodiscard]] Result<uint64_t> config_epoch() const noexcept {
        uint64_t epoch = 0;
        const ::risk_status_t st = ::risk_hierarchical_gate_config_epoch(ptr_, &epoch);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return epoch;
    }

    [[nodiscard]] ::risk_hierarchical_gate_t *get() noexcept { return ptr_; }
    [[nodiscard]] const ::risk_hierarchical_gate_t *get() const noexcept { return ptr_; }
    [[nodiscard]] explicit operator bool() const noexcept { return ptr_ != nullptr; }

private:
    ::risk_hierarchical_gate_t *ptr_{nullptr};
};

/// Move-only RAII wrapper over `risk_privileged_cap_t*`.
class PrivilegedCap final {
public:
    PrivilegedCap() noexcept = default;
    explicit PrivilegedCap(::risk_privileged_cap_t *ptr) noexcept : ptr_(ptr) {}
    ~PrivilegedCap() noexcept { reset(); }

    PrivilegedCap(const PrivilegedCap &) = delete;
    PrivilegedCap &operator=(const PrivilegedCap &) = delete;

    PrivilegedCap(PrivilegedCap &&other) noexcept : ptr_(std::exchange(other.ptr_, nullptr)) {}
    PrivilegedCap &operator=(PrivilegedCap &&other) noexcept {
        if (this != &other) {
            reset();
            ptr_ = std::exchange(other.ptr_, nullptr);
        }
        return *this;
    }

    void reset(::risk_privileged_cap_t *ptr = nullptr) noexcept {
        if (ptr_ != nullptr) {
            ::risk_privileged_cap_destroy(ptr_);
        }
        ptr_ = ptr;
    }

    [[nodiscard]] ::risk_privileged_cap_t *get() noexcept { return ptr_; }
    [[nodiscard]] const ::risk_privileged_cap_t *get() const noexcept { return ptr_; }
    [[nodiscard]] explicit operator bool() const noexcept { return ptr_ != nullptr; }

private:
    ::risk_privileged_cap_t *ptr_{nullptr};
};

struct AdmissionGatePair;

/// Move-only RAII wrapper over `risk_admission_gate_t*`.
class AdmissionGate final {
public:
    AdmissionGate() noexcept = default;
    explicit AdmissionGate(::risk_admission_gate_t *ptr) noexcept : ptr_(ptr) {}
    ~AdmissionGate() noexcept { reset(); }

    AdmissionGate(const AdmissionGate &) = delete;
    AdmissionGate &operator=(const AdmissionGate &) = delete;

    AdmissionGate(AdmissionGate &&other) noexcept : ptr_(std::exchange(other.ptr_, nullptr)) {}
    AdmissionGate &operator=(AdmissionGate &&other) noexcept {
        if (this != &other) {
            reset();
            ptr_ = std::exchange(other.ptr_, nullptr);
        }
        return *this;
    }

    [[nodiscard]] static inline Result<AdmissionGatePair> create(
        const ::risk_admission_gate_config_t &cfg,
        const ::risk_linear_tier_t *tiers,
        size_t tiers_len) noexcept;

    /// Same as `create`, from tiers with exact fractional rates such as 1/15 and 1/30.
    [[nodiscard]] static inline Result<AdmissionGatePair> create_rational(
        const ::risk_admission_gate_config_t &cfg,
        const ::risk_rational_tier_t *tiers,
        size_t tiers_len) noexcept;

    void reset(::risk_admission_gate_t *ptr = nullptr) noexcept {
        if (ptr_ != nullptr) {
            ::risk_admission_gate_destroy(ptr_);
        }
        ptr_ = ptr;
    }

    [[nodiscard]] Result<uint64_t> gate_id() const noexcept {
        uint64_t id = 0;
        const ::risk_status_t st = ::risk_admission_gate_id(ptr_, &id);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return id;
    }

    [[nodiscard]] Result<size_t> active_holds() const noexcept {
        size_t count = 0;
        const ::risk_status_t st = ::risk_admission_gate_active_holds(ptr_, &count);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return count;
    }

    [[nodiscard]] Status set_scope_limits(::risk_scope_key_t scope,
                                          const ::risk_scope_limits_t &limits) noexcept {
        return Status{::risk_admission_gate_set_scope_limits(ptr_, scope, &limits)};
    }

    [[nodiscard]] Status set_scope_mode(::risk_scope_key_t scope,
                                        ::risk_kill_switch_mode_t mode) noexcept {
        return Status{::risk_admission_gate_set_scope_mode(ptr_, scope, mode)};
    }

    [[nodiscard]] Status set_reduce_only_cause(uint64_t instrument_id,
                                               ::risk_reduce_only_cause_t cause,
                                               bool active) noexcept {
        return Status{::risk_admission_gate_set_reduce_only_cause(ptr_, instrument_id, cause,
                                                   static_cast<uint8_t>(active))};
    }

    /// From `expires_at_ns` on the market is in reduce-only.
    [[nodiscard]] Status set_market_rules_expiry(uint64_t instrument_id,
                                                 uint64_t expires_at_ns) noexcept {
        return Status{::risk_admission_gate_set_market_rules_expiry(ptr_, instrument_id, 1, expires_at_ns)};
    }

    [[nodiscard]] Status clear_market_rules_expiry(uint64_t instrument_id) noexcept {
        return Status{::risk_admission_gate_set_market_rules_expiry(ptr_, instrument_id, 0, 0)};
    }

    /// OR of every `RISK_REDUCE_ONLY_CAUSE_*` active at `now_ns`.
    [[nodiscard]] Result<::risk_reduce_only_cause_t> reduce_only_causes(
        uint64_t instrument_id, uint64_t now_ns) const noexcept {
        ::risk_reduce_only_cause_t causes = 0;
        const ::risk_status_t st =
            ::risk_admission_gate_reduce_only_causes(ptr_, instrument_id, now_ns, &causes);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return causes;
    }

    /// Writes up to `out_capacity` resting orders that add exposure and returns how many there are.
    [[nodiscard]] Result<size_t> exposure_adding_orders(
        uint64_t instrument_id,
        const ::risk_account_position_t *positions,
        size_t positions_len,
        ::risk_exposure_adding_order_t *out_orders,
        size_t out_capacity) const noexcept {
        size_t total = 0;
        const ::risk_status_t st = ::risk_admission_gate_exposure_adding_orders(
            ptr_, instrument_id, positions, positions_len, out_orders, out_capacity, &total);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return total;
    }

    [[nodiscard]] Status pre_register(const ::risk_context_t &ctx) noexcept {
        return Status{::risk_admission_gate_pre_register(ptr_, &ctx)};
    }

    [[nodiscard]] Status update_mark(uint64_t instrument_id,
                                     U128 mark_price_ticks,
                                     U128 index_price_ticks) noexcept {
        return Status{::risk_admission_gate_update_mark(ptr_, instrument_id,
                                                        mark_price_ticks.raw(),
                                                        index_price_ticks.raw())};
    }

    [[nodiscard]] Result<::risk_hold_result_t> reserve(
        const ::risk_context_t &ctx,
        const ::risk_new_order_input_t &order,
        const ::risk_account_snapshot_t &account_snapshot,
        const ::risk_scope_exposure_t *scope_exposures,
        size_t scope_exposures_len,
        const ::risk_fee_model_config_t &fee_model,
        const ::risk_reference_quote_t *quote_opt,
        uint64_t now_ns) noexcept {
        auto res = make_sized<::risk_hold_result_t>();
        const ::risk_status_t st = ::risk_admission_gate_reserve(
            ptr_, &ctx, &order, &account_snapshot, scope_exposures, scope_exposures_len,
            &fee_model, quote_opt, now_ns, &res);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return res;
    }

    [[nodiscard]] Result<::risk_hold_result_t> resize(
        const ::risk_context_t &ctx,
        uint64_t order_id,
        const ::risk_order_shape_t &old_shape,
        const ::risk_order_shape_t &new_shape,
        const ::risk_account_snapshot_t &account_snapshot,
        const ::risk_scope_exposure_t *scope_exposures,
        size_t scope_exposures_len,
        const ::risk_fee_model_config_t &fee_model,
        const ::risk_reference_quote_t *quote_opt,
        uint64_t now_ns) noexcept {
        auto res = make_sized<::risk_hold_result_t>();
        const ::risk_status_t st = ::risk_admission_gate_resize(
            ptr_, &ctx, order_id, &old_shape, &new_shape, &account_snapshot, scope_exposures,
            scope_exposures_len, &fee_model, quote_opt, now_ns, &res);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return res;
    }

    [[nodiscard]] Result<::risk_commit_outcome_t> commit(::risk_hold_token_t token,
                                                         uint64_t order_id) noexcept {
        ::risk_commit_outcome_t outcome{};
        const ::risk_status_t st =
            ::risk_admission_gate_commit(ptr_, token, order_id, &outcome);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return outcome;
    }

    [[nodiscard]] Status rollback(::risk_hold_token_t token) noexcept {
        return Status{::risk_admission_gate_rollback(ptr_, token)};
    }

    [[nodiscard]] Status rollback_replay_token(::risk_replay_token_t token) noexcept {
        return Status{::risk_admission_gate_rollback_replay_token(ptr_, token)};
    }

    [[nodiscard]] Result<::risk_hold_token_t> rebind_replay_token(
        ::risk_replay_token_t replay_token) const noexcept {
        ::risk_hold_token_t out{};
        const ::risk_status_t st =
            ::risk_admission_gate_rebind_replay_token(ptr_, replay_token, &out);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return out;
    }

    [[nodiscard]] Status rollback_replayed_token(uint64_t raw_token) noexcept {
        return Status{::risk_admission_gate_rollback_replayed_token(ptr_, raw_token)};
    }

    [[nodiscard]] Status mark_pending_cancel(uint64_t order_id) noexcept {
        return Status{::risk_admission_gate_mark_pending_cancel(ptr_, order_id)};
    }

    [[nodiscard]] Status on_fill(uint64_t order_id,
                                 uint64_t filled_lots,
                                 I128 fill_cash_quanta,
                                 I128 fee_quanta) noexcept {
        return Status{::risk_admission_gate_on_fill(
            ptr_, order_id, filled_lots, fill_cash_quanta.raw(), fee_quanta.raw())};
    }

    // Like on_fill, with the time of the fill, which an open interest limit needs.
    [[nodiscard]] Status on_fill_at(uint64_t order_id,
                                    uint64_t filled_lots,
                                    I128 fill_cash_quanta,
                                    I128 fee_quanta,
                                    uint64_t fill_time_ns) noexcept {
        return Status{::risk_admission_gate_on_fill_at(ptr_, order_id, filled_lots,
                                                       fill_cash_quanta.raw(), fee_quanta.raw(),
                                                       fill_time_ns)};
    }

    // A null config removes the limit.
    [[nodiscard]] Status set_open_interest_limit(
        uint64_t instrument_id, const ::risk_open_interest_config_t *config_opt) noexcept {
        return Status{
            ::risk_admission_gate_set_open_interest_limit(ptr_, instrument_id, config_opt)};
    }

    // Returns false when the data is older than the current one and is ignored.
    [[nodiscard]] Result<bool> update_open_interest(uint64_t instrument_id,
                                                    U128 open_interest,
                                                    U128 cap,
                                                    uint64_t timestamp_ns) noexcept {
        uint8_t accepted = 0;
        const ::risk_status_t st = ::risk_admission_gate_update_open_interest(
            ptr_, instrument_id, open_interest.raw(), cap.raw(), timestamp_ns, &accepted);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return accepted == 1;
    }

    // Returns false when the data is older than the current one and is ignored.
    [[nodiscard]] Result<bool> update_account_open_interest_capacity(
        uint64_t account_id,
        uint64_t instrument_id,
        U128 available,
        uint64_t timestamp_ns) noexcept {
        uint8_t accepted = 0;
        const ::risk_status_t st = ::risk_admission_gate_update_account_open_interest_capacity(
            ptr_, account_id, instrument_id, available.raw(), timestamp_ns, &accepted);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return accepted == 1;
    }

    [[nodiscard]] Status clear_open_interest_data(uint64_t instrument_id) noexcept {
        return Status{::risk_admission_gate_clear_open_interest_data(ptr_, instrument_id)};
    }

    [[nodiscard]] Status acknowledge_untimed_open_interest_fills(
        uint64_t instrument_id) noexcept {
        return Status{
            ::risk_admission_gate_acknowledge_untimed_open_interest_fills(ptr_, instrument_id)};
    }

    // Capacity in use by every account of the gate.
    [[nodiscard]] Result<::risk_open_interest_usage_t> open_interest_usage(
        uint64_t instrument_id) const noexcept {
        return open_interest_usage_inner(instrument_id, 0, 0);
    }

    // Capacity in use by one account.
    [[nodiscard]] Result<::risk_open_interest_usage_t> open_interest_usage(
        uint64_t instrument_id, uint64_t account_id) const noexcept {
        return open_interest_usage_inner(instrument_id, 1, account_id);
    }

    // Sets the funding reserve and limits of an instrument with its first data.
    [[nodiscard]] Status set_funding(uint64_t instrument_id,
                                     const ::risk_funding_config_t &config,
                                     const ::risk_funding_data_t &data) noexcept {
        return Status{::risk_admission_gate_set_funding(ptr_, instrument_id, &config, &data)};
    }

    // Returns false if the instrument had no funding configuration.
    [[nodiscard]] Result<bool> clear_funding(uint64_t instrument_id) noexcept {
        uint8_t removed = 0;
        const ::risk_status_t st =
            ::risk_admission_gate_clear_funding(ptr_, instrument_id, &removed);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return removed == 1;
    }

    // Returns false when the rate is older than the current one and is ignored.
    [[nodiscard]] Result<bool> update_funding(uint64_t instrument_id,
                                              const ::risk_funding_data_t &data) noexcept {
        uint8_t accepted = 0;
        const ::risk_status_t st =
            ::risk_admission_gate_update_funding(ptr_, instrument_id, &data, &accepted);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return accepted == 1;
    }

    // Records a payment already in the balance. Returns false if it was counted before.
    [[nodiscard]] Result<bool> record_funding_payment(
        uint64_t account_id,
        uint64_t instrument_id,
        const ::risk_funding_payment_t &payment) noexcept {
        uint8_t counted = 0;
        const ::risk_status_t st = ::risk_admission_gate_record_funding_payment(
            ptr_, account_id, instrument_id, &payment, &counted);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return counted == 1;
    }

    // Restarts the counters of a position whose close the gate did not see.
    [[nodiscard]] Result<bool> restart_funding_counters(uint64_t account_id,
                                                        uint64_t instrument_id) noexcept {
        uint8_t restarted = 0;
        const ::risk_status_t st = ::risk_admission_gate_restart_funding_counters(
            ptr_, account_id, instrument_id, &restarted);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return restarted == 1;
    }

    [[nodiscard]] Status reserve_funding_positions(uint32_t additional) noexcept {
        return Status{::risk_admission_gate_reserve_funding_positions(ptr_, additional)};
    }

    // Funding of a position since it was opened.
    [[nodiscard]] Result<::risk_funding_paid_t> funding_paid(
        uint64_t account_id, uint64_t instrument_id) const noexcept {
        ::risk_funding_paid_t paid{};
        const ::risk_status_t st =
            ::risk_admission_gate_funding_paid(ptr_, account_id, instrument_id, &paid);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return paid;
    }

    // Terms that the reserve of an account uses now; fails without a reserve.
    [[nodiscard]] Result<::risk_funding_terms_t> funding_terms(
        uint64_t account_id, uint64_t instrument_id) const noexcept {
        ::risk_funding_terms_t terms{};
        const ::risk_status_t st =
            ::risk_admission_gate_funding_terms(ptr_, account_id, instrument_id, &terms);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return terms;
    }

    [[nodiscard]] Status release(uint64_t order_id) noexcept {
        return Status{::risk_admission_gate_release(ptr_, order_id)};
    }

    [[nodiscard]] Status reconcile_scope_orders(const ::risk_scope_order_count_t *host_counts,
                                                size_t host_counts_len) const noexcept {
        return Status{
            ::risk_admission_gate_reconcile_scope_orders(ptr_, host_counts, host_counts_len)};
    }

    [[nodiscard]] Result<::risk_hold_result_t> evaluate_privileged(
        const PrivilegedCap &cap,
        ::risk_privileged_origin_t origin,
        const ::risk_context_t &ctx,
        const ::risk_new_order_input_t &order,
        const ::risk_account_snapshot_t &account_snapshot,
        const ::risk_fee_model_config_t &fee_model) noexcept {
        auto res = make_sized<::risk_hold_result_t>();
        const ::risk_status_t st = ::risk_admission_gate_evaluate_privileged(
            ptr_, cap.get(), origin, &ctx, &order, &account_snapshot, &fee_model, &res);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return res;
    }

    /// Chooses the leverage of an account on an instrument; `nullptr` returns to the tier table.
    /// A rejected verdict keeps the previous leverage.
    [[nodiscard]] Result<::risk_verdict_t> set_leverage(
        uint64_t account_id,
        uint64_t instrument_id,
        const ::risk_leverage_t *leverage_opt,
        const ::risk_account_snapshot_t &account_snapshot,
        const ::risk_fee_model_config_t &fee_model) noexcept {
        auto verdict = make_sized<::risk_verdict_t>();
        const ::risk_status_t st = ::risk_admission_gate_set_leverage(
            ptr_, account_id, instrument_id, leverage_opt, &account_snapshot, &fee_model, &verdict);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return verdict;
    }

    /// Sets a leverage without checks, only to restore saved state or replay an accepted change.
    [[nodiscard]] Status restore_leverage(uint64_t account_id,
                                          uint64_t instrument_id,
                                          const ::risk_leverage_t *leverage_opt) noexcept {
        return Status{::risk_admission_gate_restore_leverage(
            ptr_, account_id, instrument_id, leverage_opt)};
    }

    /// Chosen leverage; `den == 0` when the tier table applies.
    [[nodiscard]] Result<::risk_leverage_t> leverage(uint64_t account_id,
                                                     uint64_t instrument_id) const noexcept {
        uint8_t has = 0;
        ::risk_leverage_t out{};
        const ::risk_status_t st =
            ::risk_admission_gate_get_leverage(ptr_, account_id, instrument_id, &has, &out);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return out;
    }

    /// Copies up to `capacity` chosen leverages and returns the total number of them.
    [[nodiscard]] Result<size_t> leverages(::risk_account_leverage_t *out_entries,
                                           size_t capacity) const noexcept {
        uintptr_t total = 0;
        const ::risk_status_t st =
            ::risk_admission_gate_leverages(ptr_, out_entries, capacity, &total);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return static_cast<size_t>(total);
    }

    /// Registers a collateral pool. From then on, every instrument needs a pool.
    [[nodiscard]] Status register_pool(const ::risk_collateral_pool_t &pool,
                                       const ::risk_linear_tier_t *tiers,
                                       size_t tiers_len) noexcept {
        return Status{::risk_admission_gate_register_pool(ptr_, &pool, tiers, tiers_len)};
    }

    /// Same as `register_pool`, from tiers with exact fractional rates such as 1/15 and 1/30.
    [[nodiscard]] Status register_pool_rational(const ::risk_collateral_pool_t &pool,
                                                const ::risk_rational_tier_t *tiers,
                                                size_t tiers_len) noexcept {
        return Status{
            ::risk_admission_gate_register_pool_rational(ptr_, &pool, tiers, tiers_len)};
    }

    [[nodiscard]] Status set_default_pool_asset(uint64_t asset_id) noexcept {
        return Status{::risk_admission_gate_set_default_pool_asset(ptr_, asset_id)};
    }

    [[nodiscard]] Status assign_instrument_pool(uint64_t instrument_id, uint64_t pool_id) noexcept {
        return Status{::risk_admission_gate_assign_instrument_pool(ptr_, instrument_id, pool_id)};
    }

    /// `positions` lists the position of every account on the instrument, zeros included. An
    /// instrument in an isolated margin mode must return to cross margin first.
    [[nodiscard]] Status change_instrument_pool(uint64_t instrument_id,
                                                uint64_t pool_id,
                                                const ::risk_account_position_t *positions,
                                                size_t positions_len) noexcept {
        return Status{::risk_admission_gate_change_instrument_pool(ptr_, instrument_id, pool_id,
                                                                   positions, positions_len)};
    }

    /// Value of one cash unit of the pool in cash units of the default pool.
    [[nodiscard]] Status set_pool_valuation(uint64_t pool_id,
                                            U128 numerator,
                                            U128 denominator) noexcept {
        return Status{::risk_admission_gate_set_pool_valuation(ptr_, pool_id, numerator.raw(),
                                                               denominator.raw())};
    }

    [[nodiscard]] Status clear_pool_valuation(uint64_t pool_id) noexcept {
        return Status{::risk_admission_gate_clear_pool_valuation(ptr_, pool_id)};
    }

    /// Pool of an instrument; `first` is false when it needs an assignment.
    [[nodiscard]] Result<std::pair<bool, uint64_t>> instrument_pool(
        uint64_t instrument_id) const noexcept {
        uint8_t assigned = 0;
        uint64_t pool_id = 0;
        const ::risk_status_t st =
            ::risk_admission_gate_instrument_pool(ptr_, instrument_id, &assigned, &pool_id);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return std::pair<bool, uint64_t>{assigned != 0, pool_id};
    }

    /// Reserved cash and base quanta of `(account_id, pool_id)`.
    [[nodiscard]] Result<std::pair<::risk_i128_t, ::risk_u128_t>> pool_reserved(
        uint64_t account_id, uint64_t pool_id) const noexcept {
        ::risk_i128_t cash{};
        ::risk_u128_t base{};
        const ::risk_status_t st =
            ::risk_admission_gate_pool_reserved(ptr_, account_id, pool_id, &cash, &base);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return std::pair<::risk_i128_t, ::risk_u128_t>{cash, base};
    }

    /// Changes the margin mode of an account on an instrument that is not in use.
    [[nodiscard]] Result<::risk_verdict_t> set_margin_mode(
        uint64_t account_id,
        uint64_t instrument_id,
        ::risk_margin_mode_t mode,
        const ::risk_account_snapshot_t &account_snapshot) noexcept {
        auto verdict = make_sized<::risk_verdict_t>();
        const ::risk_status_t st = ::risk_admission_gate_set_margin_mode(
            ptr_, account_id, instrument_id, mode, &account_snapshot, &verdict);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return verdict;
    }

    /// Sets a margin mode without the host figures, only to restore saved state or replay.
    [[nodiscard]] Result<::risk_verdict_t> restore_margin_mode(
        uint64_t account_id,
        uint64_t instrument_id,
        ::risk_margin_mode_t mode) noexcept {
        auto verdict = make_sized<::risk_verdict_t>();
        const ::risk_status_t st = ::risk_admission_gate_restore_margin_mode(
            ptr_, account_id, instrument_id, mode, &verdict);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return verdict;
    }

    [[nodiscard]] Result<::risk_margin_mode_t> margin_mode(uint64_t account_id,
                                                          uint64_t instrument_id) const noexcept {
        ::risk_margin_mode_t mode = RISK_MARGIN_MODE_CROSS;
        const ::risk_status_t st =
            ::risk_admission_gate_get_margin_mode(ptr_, account_id, instrument_id, &mode);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return mode;
    }

    /// Copies up to `capacity` isolated instruments and returns the total number of them.
    [[nodiscard]] Result<size_t> margin_modes(::risk_account_margin_mode_t *out_entries,
                                              size_t capacity) const noexcept {
        uintptr_t total = 0;
        const ::risk_status_t st =
            ::risk_admission_gate_margin_modes(ptr_, out_entries, capacity, &total);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return static_cast<size_t>(total);
    }

    /// Kind and identifier of the bucket that backs an instrument; `first` is false when the
    /// instrument needs a pool.
    [[nodiscard]] Result<std::pair<bool, std::pair<::risk_margin_bucket_t, uint64_t>>>
    margin_bucket(uint64_t account_id, uint64_t instrument_id) const noexcept {
        uint8_t assigned = 0;
        ::risk_margin_bucket_t kind = RISK_MARGIN_BUCKET_POOL;
        uint64_t id = 0;
        const ::risk_status_t st = ::risk_admission_gate_margin_bucket(
            ptr_, account_id, instrument_id, &assigned, &kind, &id);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return std::pair<bool, std::pair<::risk_margin_bucket_t, uint64_t>>{assigned != 0,
                                                                            {kind, id}};
    }

    /// Reserved cash and base quanta of an isolated instrument, without the margin of its orders.
    [[nodiscard]] Result<std::pair<::risk_i128_t, ::risk_u128_t>> isolated_reserved(
        uint64_t account_id, uint64_t instrument_id) const noexcept {
        ::risk_i128_t cash{};
        ::risk_u128_t base{};
        const ::risk_status_t st = ::risk_admission_gate_isolated_reserved(
            ptr_, account_id, instrument_id, &cash, &base);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return std::pair<::risk_i128_t, ::risk_u128_t>{cash, base};
    }

    /// Collateral and margin of one bucket; it has no meaning when the verdict is a rejection.
    [[nodiscard]] Result<std::pair<::risk_verdict_t, ::risk_bucket_margin_t>> bucket_margin(
        uint64_t account_id,
        ::risk_margin_bucket_t kind,
        uint64_t id,
        const ::risk_account_snapshot_t &account_snapshot,
        const ::risk_fee_model_config_t &fee_model) noexcept {
        auto verdict = make_sized<::risk_verdict_t>();
        ::risk_bucket_margin_t margin{};
        const ::risk_status_t st = ::risk_admission_gate_bucket_margin(
            ptr_, account_id, kind, id, &account_snapshot, &fee_model, &verdict, &margin);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return std::pair<::risk_verdict_t, ::risk_bucket_margin_t>{verdict, margin};
    }

    /// Margin of every isolated instrument of the pool and then of its cross bucket. `second` is
    /// the total number of entries, `0` on a rejection.
    [[nodiscard]] Result<std::pair<::risk_verdict_t, size_t>> account_margins(
        uint64_t account_id,
        const ::risk_account_snapshot_t &account_snapshot,
        const ::risk_fee_model_config_t &fee_model,
        ::risk_bucket_margin_t *out_entries,
        size_t capacity) noexcept {
        auto verdict = make_sized<::risk_verdict_t>();
        uintptr_t total = 0;
        const ::risk_status_t st = ::risk_admission_gate_account_margins(
            ptr_, account_id, &account_snapshot, &fee_model, &verdict, out_entries, capacity,
            &total);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return std::pair<::risk_verdict_t, size_t>{verdict, static_cast<size_t>(total)};
    }

    /// Checks that `amount` can move from the pool to an isolated position. The host moves it.
    [[nodiscard]] Result<::risk_verdict_t> check_isolated_deposit(
        uint64_t account_id,
        uint64_t instrument_id,
        I128 amount,
        const ::risk_account_snapshot_t &account_snapshot,
        const ::risk_fee_model_config_t &fee_model) noexcept {
        auto verdict = make_sized<::risk_verdict_t>();
        const ::risk_status_t st = ::risk_admission_gate_check_isolated_deposit(
            ptr_, account_id, instrument_id, amount.raw(), &account_snapshot, &fee_model, &verdict);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return verdict;
    }

    /// Checks that `amount` can move from an isolated position to the pool.
    [[nodiscard]] Result<::risk_verdict_t> check_isolated_withdrawal(
        uint64_t account_id,
        uint64_t instrument_id,
        I128 amount,
        I128 transfer_requirement,
        const ::risk_account_snapshot_t &account_snapshot,
        const ::risk_fee_model_config_t &fee_model) noexcept {
        auto verdict = make_sized<::risk_verdict_t>();
        const ::risk_status_t st = ::risk_admission_gate_check_isolated_withdrawal(
            ptr_, account_id, instrument_id, amount.raw(), transfer_requirement.raw(),
            &account_snapshot, &fee_model, &verdict);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return verdict;
    }

    /// Transfers between an isolated position and its pool that `fill` causes. They have no
    /// meaning when the verdict is a rejection.
    [[nodiscard]] Result<std::pair<::risk_verdict_t, ::risk_isolated_settlement_t>>
    settle_isolated_fill(uint64_t account_id, const ::risk_isolated_fill_t &fill) const noexcept {
        auto verdict = make_sized<::risk_verdict_t>();
        auto settlement = make_sized<::risk_isolated_settlement_t>();
        const ::risk_status_t st = ::risk_admission_gate_settle_isolated_fill(
            ptr_, account_id, &fill, &verdict, &settlement);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return std::pair<::risk_verdict_t, ::risk_isolated_settlement_t>{verdict, settlement};
    }

    [[nodiscard]] ::risk_admission_gate_t *get() noexcept { return ptr_; }
    [[nodiscard]] const ::risk_admission_gate_t *get() const noexcept { return ptr_; }
    [[nodiscard]] explicit operator bool() const noexcept { return ptr_ != nullptr; }

private:
    [[nodiscard]] Result<::risk_open_interest_usage_t> open_interest_usage_inner(
        uint64_t instrument_id, uint8_t has_account, uint64_t account_id) const noexcept {
        ::risk_open_interest_usage_t usage{};
        const ::risk_status_t st = ::risk_admission_gate_open_interest_usage(
            ptr_, instrument_id, has_account, account_id, &usage);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return usage;
    }

    ::risk_admission_gate_t *ptr_{nullptr};
};

/// Pair of `AdmissionGate` and optional `PrivilegedCap` returned by `AdmissionGate::create`.
struct AdmissionGatePair final {
    AdmissionGate gate;
    PrivilegedCap cap;
};

[[nodiscard]] inline Result<AdmissionGatePair> AdmissionGate::create(
    const ::risk_admission_gate_config_t &cfg,
    const ::risk_linear_tier_t *tiers,
    size_t tiers_len) noexcept {
    ::risk_admission_gate_t *raw_gate = nullptr;
    ::risk_privileged_cap_t *raw_cap = nullptr;
    const ::risk_status_t st =
        ::risk_admission_gate_create(&cfg, tiers, tiers_len, &raw_gate, &raw_cap);
    if (st != RISK_STATUS_OK) {
        return Status{st};
    }
    return AdmissionGatePair{AdmissionGate{raw_gate}, PrivilegedCap{raw_cap}};
}

[[nodiscard]] inline Result<AdmissionGatePair> AdmissionGate::create_rational(
    const ::risk_admission_gate_config_t &cfg,
    const ::risk_rational_tier_t *tiers,
    size_t tiers_len) noexcept {
    ::risk_admission_gate_t *raw_gate = nullptr;
    ::risk_privileged_cap_t *raw_cap = nullptr;
    const ::risk_status_t st =
        ::risk_admission_gate_create_rational(&cfg, tiers, tiers_len, &raw_gate, &raw_cap);
    if (st != RISK_STATUS_OK) {
        return Status{st};
    }
    return AdmissionGatePair{AdmissionGate{raw_gate}, PrivilegedCap{raw_cap}};
}

/// Builds the exact rates of a tier from its maximum leverage (`leverage_num / leverage_den`) and
/// the fraction of the initial rate required as maintenance.
[[nodiscard]] inline Result<::risk_rational_tier_t> rational_tier_from_leverage(
    U128 floor_notional,
    uint64_t leverage_num,
    uint64_t leverage_den,
    uint64_t maintenance_fraction_num,
    uint64_t maintenance_fraction_den) noexcept {
    ::risk_rational_tier_t out{};
    const ::risk_status_t st = ::risk_rational_tier_from_leverage(
        floor_notional.raw(), leverage_num, leverage_den, maintenance_fraction_num,
        maintenance_fraction_den, &out);
    if (st != RISK_STATUS_OK) {
        return Status{st};
    }
    return out;
}

/// Move-only RAII wrapper over `risk_monitor_t*`.
class RiskMonitor final {
public:
    RiskMonitor() noexcept = default;
    explicit RiskMonitor(::risk_monitor_t *ptr) noexcept : ptr_(ptr) {}
    ~RiskMonitor() noexcept { reset(); }

    RiskMonitor(const RiskMonitor &) = delete;
    RiskMonitor &operator=(const RiskMonitor &) = delete;

    RiskMonitor(RiskMonitor &&other) noexcept : ptr_(std::exchange(other.ptr_, nullptr)) {}
    RiskMonitor &operator=(RiskMonitor &&other) noexcept {
        if (this != &other) {
            reset();
            ptr_ = std::exchange(other.ptr_, nullptr);
        }
        return *this;
    }

    [[nodiscard]] static Result<RiskMonitor> create(const ::risk_monitor_config_t &cfg,
                                                    I128 initial_equity,
                                                    uint64_t now_ns) noexcept {
        ::risk_monitor_t *raw = nullptr;
        const ::risk_status_t st =
            ::risk_monitor_create(&cfg, initial_equity.raw(), now_ns, &raw);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return RiskMonitor{raw};
    }

    void reset(::risk_monitor_t *ptr = nullptr) noexcept {
        if (ptr_ != nullptr) {
            ::risk_monitor_destroy(ptr_);
        }
        ptr_ = ptr;
    }

    [[nodiscard]] Status reserve_reject_window(size_t additional) noexcept {
        return Status{::risk_monitor_reserve_reject_window(ptr_, additional)};
    }

    [[nodiscard]] Result<::risk_kill_switch_mode_t> current_mode() const noexcept {
        ::risk_kill_switch_mode_t mode{};
        const ::risk_status_t st = ::risk_monitor_current_mode(ptr_, &mode);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return mode;
    }

    [[nodiscard]] Result<::risk_monitor_actions_t> on_equity_update(I128 equity) noexcept {
        auto actions = make_sized<::risk_monitor_actions_t>();
        const ::risk_status_t st =
            ::risk_monitor_on_equity_update(ptr_, equity.raw(), &actions);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return actions;
    }

    [[nodiscard]] Result<::risk_monitor_actions_t> on_trade_pnl(I128 realized_pnl) noexcept {
        auto actions = make_sized<::risk_monitor_actions_t>();
        const ::risk_status_t st =
            ::risk_monitor_on_trade_pnl(ptr_, realized_pnl.raw(), &actions);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return actions;
    }

    [[nodiscard]] Result<::risk_monitor_actions_t> on_reject(uint64_t now_ns) noexcept {
        auto actions = make_sized<::risk_monitor_actions_t>();
        const ::risk_status_t st = ::risk_monitor_on_reject(ptr_, now_ns, &actions);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return actions;
    }

    [[nodiscard]] Status on_heartbeat(uint64_t now_ns) noexcept {
        return Status{::risk_monitor_on_heartbeat(ptr_, now_ns)};
    }

    [[nodiscard]] Result<::risk_monitor_actions_t> check_deadman(uint64_t now_ns) noexcept {
        auto actions = make_sized<::risk_monitor_actions_t>();
        const ::risk_status_t st = ::risk_monitor_check_deadman(ptr_, now_ns, &actions);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return actions;
    }

    /// Starts a session at `equity`. A tripped monitor stays tripped until `rearm`.
    [[nodiscard]] Status start_session(I128 equity) noexcept {
        return Status{::risk_monitor_start_session(ptr_, equity.raw())};
    }

    /// Returns to the active mode. `len` is 0 when the monitor was already active.
    [[nodiscard]] Result<::risk_monitor_actions_t> rearm() noexcept {
        auto actions = make_sized<::risk_monitor_actions_t>();
        const ::risk_status_t st = ::risk_monitor_rearm(ptr_, &actions);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return actions;
    }

    /// Records a deposit (`amount > 0`) or a withdrawal (`amount < 0`).
    [[nodiscard]] Status apply_cash_flow(I128 amount) noexcept {
        return Status{::risk_monitor_apply_cash_flow(ptr_, amount.raw())};
    }

    [[nodiscard]] ::risk_monitor_t *get() noexcept { return ptr_; }
    [[nodiscard]] const ::risk_monitor_t *get() const noexcept { return ptr_; }
    [[nodiscard]] explicit operator bool() const noexcept { return ptr_ != nullptr; }

private:
    ::risk_monitor_t *ptr_{nullptr};
};

/// Move-only RAII wrapper over `risk_token_bucket_t*`.
class TokenBucket final {
public:
    TokenBucket() noexcept = default;
    explicit TokenBucket(::risk_token_bucket_t *ptr) noexcept : ptr_(ptr) {}
    ~TokenBucket() noexcept { reset(); }

    TokenBucket(const TokenBucket &) = delete;
    TokenBucket &operator=(const TokenBucket &) = delete;

    TokenBucket(TokenBucket &&other) noexcept : ptr_(std::exchange(other.ptr_, nullptr)) {}
    TokenBucket &operator=(TokenBucket &&other) noexcept {
        if (this != &other) {
            reset();
            ptr_ = std::exchange(other.ptr_, nullptr);
        }
        return *this;
    }

    [[nodiscard]] static Result<TokenBucket> create(uint64_t capacity,
                                                    uint64_t rate_per_sec,
                                                    uint64_t initial_ts_ns,
                                                    bool exempt_cancels) noexcept {
        ::risk_token_bucket_t *raw = nullptr;
        const ::risk_status_t st = ::risk_token_bucket_create(
            capacity, rate_per_sec, initial_ts_ns, exempt_cancels ? 1u : 0u, &raw);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return TokenBucket{raw};
    }

    void reset(::risk_token_bucket_t *ptr = nullptr) noexcept {
        if (ptr_ != nullptr) {
            ::risk_token_bucket_destroy(ptr_);
        }
        ptr_ = ptr;
    }

    [[nodiscard]] Status refill(uint64_t now_ns) noexcept {
        return Status{::risk_token_bucket_refill(ptr_, now_ns)};
    }

    [[nodiscard]] Result<bool> try_consume(uint64_t now_ns,
                                           uint64_t cost,
                                           bool is_cancel) noexcept {
        uint8_t allowed = 0;
        const ::risk_status_t st =
            ::risk_token_bucket_try_consume(ptr_, now_ns, cost, is_cancel ? 1u : 0u, &allowed);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return allowed != 0;
    }

    [[nodiscard]] Result<U128> scaled_tokens() const noexcept {
        ::risk_u128_t out{};
        const ::risk_status_t st = ::risk_token_bucket_scaled_tokens(ptr_, &out);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return U128::from_raw(out);
    }

    [[nodiscard]] Result<uint64_t> whole_tokens() const noexcept {
        uint64_t out = 0;
        const ::risk_status_t st = ::risk_token_bucket_whole_tokens(ptr_, &out);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return out;
    }

    [[nodiscard]] explicit operator bool() const noexcept { return ptr_ != nullptr; }

private:
    ::risk_token_bucket_t *ptr_{nullptr};
};

/// Move-only RAII wrapper over `risk_action_quota_t*`.
class ActionQuota final {
public:
    ActionQuota() noexcept = default;
    explicit ActionQuota(::risk_action_quota_t *ptr) noexcept : ptr_(ptr) {}
    ~ActionQuota() noexcept { reset(); }

    ActionQuota(const ActionQuota &) = delete;
    ActionQuota &operator=(const ActionQuota &) = delete;

    ActionQuota(ActionQuota &&other) noexcept : ptr_(std::exchange(other.ptr_, nullptr)) {}
    ActionQuota &operator=(ActionQuota &&other) noexcept {
        if (this != &other) {
            reset();
            ptr_ = std::exchange(other.ptr_, nullptr);
        }
        return *this;
    }

    [[nodiscard]] static Result<ActionQuota> create(::risk_action_quota_config_t cfg,
                                                    uint64_t initial_ts_ns) noexcept {
        cfg.struct_size = static_cast<uint32_t>(sizeof(cfg));
        ::risk_action_quota_t *raw = nullptr;
        const ::risk_status_t st = ::risk_action_quota_create(&cfg, initial_ts_ns, &raw);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return ActionQuota{raw};
    }

    void reset(::risk_action_quota_t *ptr = nullptr) noexcept {
        if (ptr_ != nullptr) {
            ::risk_action_quota_destroy(ptr_);
        }
        ptr_ = ptr;
    }

    /// Checks a batch without using quota.
    [[nodiscard]] Result<::risk_verdict_t> check(uint64_t now_ns,
                                                 const ::risk_quota_action_t *actions,
                                                 size_t len) const noexcept {
        auto verdict = make_sized<::risk_verdict_t>();
        const ::risk_status_t st =
            ::risk_action_quota_check(ptr_, now_ns, actions, len, &verdict);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return verdict;
    }

    /// Uses quota for a batch about to be sent, or rejects it whole.
    [[nodiscard]] Result<::risk_verdict_t> try_consume(uint64_t now_ns,
                                                       const ::risk_quota_action_t *actions,
                                                       size_t len) noexcept {
        auto verdict = make_sized<::risk_verdict_t>();
        const ::risk_status_t st =
            ::risk_action_quota_try_consume(ptr_, now_ns, actions, len, &verdict);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return verdict;
    }

    /// Adds the credit of a fill; `false` when the last report already includes it.
    [[nodiscard]] Result<bool> record_fill(uint64_t now_ns,
                                           uint64_t fill_ts_ns,
                                           U128 notional) noexcept {
        uint8_t counted = 0;
        const ::risk_status_t st =
            ::risk_action_quota_record_fill(ptr_, now_ns, fill_ts_ns, notional.raw(), &counted);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return counted != 0;
    }

    /// Applies a venue report; `false` when it is not later than the last one applied.
    [[nodiscard]] Result<bool> resync(uint64_t now_ns,
                                      ::risk_action_quota_report_t report) noexcept {
        report.struct_size = static_cast<uint32_t>(sizeof(report));
        uint8_t applied = 0;
        const ::risk_status_t st = ::risk_action_quota_resync(ptr_, now_ns, &report, &applied);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return applied != 0;
    }

    [[nodiscard]] Result<::risk_action_quota_status_t> status() const noexcept {
        auto out = make_sized<::risk_action_quota_status_t>();
        const ::risk_status_t st = ::risk_action_quota_status(ptr_, &out);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return out;
    }

    [[nodiscard]] explicit operator bool() const noexcept { return ptr_ != nullptr; }

private:
    ::risk_action_quota_t *ptr_{nullptr};
};

/// Computes the ADL exposure indicator of one position without any state.
[[nodiscard]] inline Result<::risk_adl_indicator_t> adl_indicator(
    ::risk_adl_formula_t formula, const ::risk_position_entry_t &position,
    I128 account_value_quanta) noexcept {
    ::risk_adl_indicator_t out{};
    const ::risk_status_t st =
        ::risk_adl_indicator(formula, &position, account_value_quanta.raw(), &out);
    if (st != RISK_STATUS_OK) {
        return Status{st};
    }
    return out;
}

/// Move-only RAII wrapper over `risk_adl_monitor_t*`.
class AdlMonitor final {
public:
    AdlMonitor() noexcept = default;
    explicit AdlMonitor(::risk_adl_monitor_t *ptr) noexcept : ptr_(ptr) {}
    ~AdlMonitor() noexcept { reset_handle(); }

    AdlMonitor(const AdlMonitor &) = delete;
    AdlMonitor &operator=(const AdlMonitor &) = delete;

    AdlMonitor(AdlMonitor &&other) noexcept : ptr_(std::exchange(other.ptr_, nullptr)) {}
    AdlMonitor &operator=(AdlMonitor &&other) noexcept {
        if (this != &other) {
            reset_handle();
            ptr_ = std::exchange(other.ptr_, nullptr);
        }
        return *this;
    }

    [[nodiscard]] static Result<AdlMonitor> create(::risk_adl_monitor_config_t cfg) noexcept {
        cfg.struct_size = static_cast<uint32_t>(sizeof(cfg));
        ::risk_adl_monitor_t *raw = nullptr;
        const ::risk_status_t st = ::risk_adl_monitor_create(&cfg, &raw);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return AdlMonitor{raw};
    }

    /// Evaluates a position and updates its alert. `thresholds` replaces those of the
    /// configuration for this call.
    [[nodiscard]] Result<::risk_adl_update_t> observe(
        ::risk_adl_exposure_t exposure,
        const ::risk_adl_thresholds_t *thresholds = nullptr) noexcept {
        exposure.struct_size = static_cast<uint32_t>(sizeof(exposure));
        auto out = make_sized<::risk_adl_update_t>();
        const ::risk_status_t st = ::risk_adl_monitor_observe(ptr_, &exposure, thresholds, &out);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return out;
    }

    [[nodiscard]] Result<bool> is_raised(uint64_t account_id, uint64_t pool_id,
                                         uint64_t instrument_id) const noexcept {
        uint8_t raised = 0;
        const ::risk_status_t st =
            ::risk_adl_monitor_is_raised(ptr_, account_id, pool_id, instrument_id, &raised);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return raised != 0;
    }

    /// Discards the state of a position; `true` if its alert was raised.
    [[nodiscard]] Result<bool> reset(uint64_t account_id, uint64_t pool_id,
                                     uint64_t instrument_id) noexcept {
        uint8_t was_raised = 0;
        const ::risk_status_t st =
            ::risk_adl_monitor_reset(ptr_, account_id, pool_id, instrument_id, &was_raised);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return was_raised != 0;
    }

    /// Number of raised alerts.
    [[nodiscard]] Result<size_t> raised_len() const noexcept {
        size_t len = 0;
        const ::risk_status_t st = ::risk_adl_monitor_raised_len(ptr_, &len);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return len;
    }

    /// Raised alert number `index`; save them all to rebuild the monitor with `restore`.
    [[nodiscard]] Result<::risk_adl_raised_position_t> raised_at(size_t index) const noexcept {
        ::risk_adl_raised_position_t out{};
        const ::risk_status_t st = ::risk_adl_monitor_raised_at(ptr_, index, &out);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return out;
    }

    /// Marks an alert as raised without reporting it, to restore saved state.
    [[nodiscard]] Status restore(const ::risk_adl_raised_position_t &position) noexcept {
        return Status{::risk_adl_monitor_restore(ptr_, &position)};
    }

    [[nodiscard]] explicit operator bool() const noexcept { return ptr_ != nullptr; }

private:
    void reset_handle() noexcept {
        if (ptr_ != nullptr) {
            ::risk_adl_monitor_destroy(ptr_);
        }
        ptr_ = nullptr;
    }

    ::risk_adl_monitor_t *ptr_{nullptr};
};

/// Move-only RAII wrapper over `risk_ring_window_t*`.
class RingWindow final {
public:
    RingWindow() noexcept = default;
    explicit RingWindow(::risk_ring_window_t *ptr) noexcept : ptr_(ptr) {}
    ~RingWindow() noexcept { reset(); }

    RingWindow(const RingWindow &) = delete;
    RingWindow &operator=(const RingWindow &) = delete;

    RingWindow(RingWindow &&other) noexcept : ptr_(std::exchange(other.ptr_, nullptr)) {}
    RingWindow &operator=(RingWindow &&other) noexcept {
        if (this != &other) {
            reset();
            ptr_ = std::exchange(other.ptr_, nullptr);
        }
        return *this;
    }

    [[nodiscard]] static Result<RingWindow> create(size_t max_commands,
                                                   uint64_t window_ns,
                                                   bool exempt_cancels) noexcept {
        ::risk_ring_window_t *raw = nullptr;
        const ::risk_status_t st =
            ::risk_ring_window_create(max_commands, window_ns, exempt_cancels ? 1u : 0u, &raw);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return RingWindow{raw};
    }

    void reset(::risk_ring_window_t *ptr = nullptr) noexcept {
        if (ptr_ != nullptr) {
            ::risk_ring_window_destroy(ptr_);
        }
        ptr_ = ptr;
    }

    [[nodiscard]] Result<bool> check_and_record(uint64_t now_ns, bool is_cancel) noexcept {
        uint8_t allowed = 0;
        const ::risk_status_t st =
            ::risk_ring_window_check_and_record(ptr_, now_ns, is_cancel ? 1u : 0u, &allowed);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return allowed != 0;
    }

    [[nodiscard]] Result<size_t> current_count() const noexcept {
        size_t count = 0;
        const ::risk_status_t st = ::risk_ring_window_current_count(ptr_, &count);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return count;
    }

    [[nodiscard]] explicit operator bool() const noexcept { return ptr_ != nullptr; }

private:
    ::risk_ring_window_t *ptr_{nullptr};
};

/// Move-only RAII wrapper over `risk_bucketed_window_t*`.
class BucketedWindow final {
public:
    BucketedWindow() noexcept = default;
    explicit BucketedWindow(::risk_bucketed_window_t *ptr) noexcept : ptr_(ptr) {}
    ~BucketedWindow() noexcept { reset(); }

    BucketedWindow(const BucketedWindow &) = delete;
    BucketedWindow &operator=(const BucketedWindow &) = delete;

    BucketedWindow(BucketedWindow &&other) noexcept
        : ptr_(std::exchange(other.ptr_, nullptr)) {}
    BucketedWindow &operator=(BucketedWindow &&other) noexcept {
        if (this != &other) {
            reset();
            ptr_ = std::exchange(other.ptr_, nullptr);
        }
        return *this;
    }

    [[nodiscard]] static Result<BucketedWindow> create(uint64_t max_commands,
                                                       uint64_t window_ns,
                                                       size_t num_buckets,
                                                       bool exempt_cancels) noexcept {
        ::risk_bucketed_window_t *raw = nullptr;
        const ::risk_status_t st = ::risk_bucketed_window_create(
            max_commands, window_ns, num_buckets, exempt_cancels ? 1u : 0u, &raw);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return BucketedWindow{raw};
    }

    void reset(::risk_bucketed_window_t *ptr = nullptr) noexcept {
        if (ptr_ != nullptr) {
            ::risk_bucketed_window_destroy(ptr_);
        }
        ptr_ = ptr;
    }

    [[nodiscard]] Result<bool> check_and_record(uint64_t now_ns, bool is_cancel) noexcept {
        uint8_t allowed = 0;
        const ::risk_status_t st = ::risk_bucketed_window_check_and_record(
            ptr_, now_ns, is_cancel ? 1u : 0u, &allowed);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return allowed != 0;
    }

    [[nodiscard]] explicit operator bool() const noexcept { return ptr_ != nullptr; }

private:
    ::risk_bucketed_window_t *ptr_{nullptr};
};

/// Move-only RAII wrapper over `risk_borrow_tracker_t*`.
class BorrowTracker final {
public:
    BorrowTracker() noexcept = default;
    explicit BorrowTracker(::risk_borrow_tracker_t *ptr) noexcept : ptr_(ptr) {}
    ~BorrowTracker() noexcept { reset(); }

    BorrowTracker(const BorrowTracker &) = delete;
    BorrowTracker &operator=(const BorrowTracker &) = delete;

    BorrowTracker(BorrowTracker &&other) noexcept : ptr_(std::exchange(other.ptr_, nullptr)) {}
    BorrowTracker &operator=(BorrowTracker &&other) noexcept {
        if (this != &other) {
            reset();
            ptr_ = std::exchange(other.ptr_, nullptr);
        }
        return *this;
    }

    [[nodiscard]] static Result<BorrowTracker> create() noexcept {
        ::risk_borrow_tracker_t *raw = nullptr;
        const ::risk_status_t st = ::risk_borrow_tracker_create(&raw);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return BorrowTracker{raw};
    }

    void reset(::risk_borrow_tracker_t *ptr = nullptr) noexcept {
        if (ptr_ != nullptr) {
            ::risk_borrow_tracker_destroy(ptr_);
        }
        ptr_ = ptr;
    }

    [[nodiscard]] Status set_allocated_borrow(uint64_t account_id,
                                              uint64_t asset_id,
                                              uint64_t qty) noexcept {
        return Status{::risk_borrow_tracker_set_allocated_borrow(ptr_, account_id, asset_id, qty)};
    }

    [[nodiscard]] Result<uint64_t> allocated_borrow(uint64_t account_id,
                                                    uint64_t asset_id) const noexcept {
        uint64_t qty = 0;
        const ::risk_status_t st =
            ::risk_borrow_tracker_allocated_borrow(ptr_, account_id, asset_id, &qty);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return qty;
    }

    [[nodiscard]] Result<::risk_verdict_t> check_short_locate(uint64_t account_id,
                                                              uint64_t asset_id,
                                                              I128 current_position,
                                                              uint64_t resting_short_sells,
                                                              uint64_t sell_qty) const noexcept {
        auto verdict = make_sized<::risk_verdict_t>();
        const ::risk_status_t st = ::risk_borrow_tracker_check_short_locate(
            ptr_, account_id, asset_id, current_position.raw(), resting_short_sells, sell_qty,
            &verdict);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return verdict;
    }

    [[nodiscard]] explicit operator bool() const noexcept { return ptr_ != nullptr; }

private:
    ::risk_borrow_tracker_t *ptr_{nullptr};
};

/// Move-only RAII wrapper over `risk_luld_breaker_t*`.
class LuldBreaker final {
public:
    LuldBreaker() noexcept = default;
    explicit LuldBreaker(::risk_luld_breaker_t *ptr) noexcept : ptr_(ptr) {}
    ~LuldBreaker() noexcept { reset(); }

    LuldBreaker(const LuldBreaker &) = delete;
    LuldBreaker &operator=(const LuldBreaker &) = delete;

    LuldBreaker(LuldBreaker &&other) noexcept : ptr_(std::exchange(other.ptr_, nullptr)) {}
    LuldBreaker &operator=(LuldBreaker &&other) noexcept {
        if (this != &other) {
            reset();
            ptr_ = std::exchange(other.ptr_, nullptr);
        }
        return *this;
    }

    [[nodiscard]] static Result<LuldBreaker> create(uint32_t threshold_bps,
                                                    uint64_t window_ns,
                                                    uint64_t cooldown_ns,
                                                    U128 initial_price_ticks,
                                                    uint64_t now_ns) noexcept {
        ::risk_luld_breaker_t *raw = nullptr;
        const ::risk_status_t st = ::risk_luld_breaker_create(
            threshold_bps, window_ns, cooldown_ns, initial_price_ticks.raw(), now_ns, &raw);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return LuldBreaker{raw};
    }

    void reset(::risk_luld_breaker_t *ptr = nullptr) noexcept {
        if (ptr_ != nullptr) {
            ::risk_luld_breaker_destroy(ptr_);
        }
        ptr_ = ptr;
    }

    [[nodiscard]] Result<bool> is_halted(uint64_t now_ns) const noexcept {
        uint8_t halted = 0;
        const ::risk_status_t st = ::risk_luld_breaker_is_halted(ptr_, now_ns, &halted);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return halted != 0;
    }

    [[nodiscard]] Result<::risk_verdict_t> observe_price(U128 price_ticks,
                                                         uint64_t now_ns) noexcept {
        auto verdict = make_sized<::risk_verdict_t>();
        const ::risk_status_t st =
            ::risk_luld_breaker_observe_price(ptr_, price_ticks.raw(), now_ns, &verdict);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return verdict;
    }

    [[nodiscard]] explicit operator bool() const noexcept { return ptr_ != nullptr; }

private:
    ::risk_luld_breaker_t *ptr_{nullptr};
};

/// Computes the open order limit earned by `traded_volume`:
/// `min(cap, base + traded_volume / volume_step)`.
[[nodiscard]] inline Result<uint32_t> open_order_limit_at(uint32_t base,
                                                          ::risk_u128_t volume_step,
                                                          uint32_t cap,
                                                          ::risk_u128_t traded_volume) noexcept {
    uint32_t limit = 0;
    const ::risk_status_t st =
        ::risk_open_order_limit_at(base, volume_step, cap, traded_volume, &limit);
    if (st != RISK_STATUS_OK) {
        return Status{st};
    }
    return limit;
}

/// Evaluates Order-to-Trade Ratio (OTR) threshold.
[[nodiscard]] inline Result<bool> check_otr(uint64_t order_messages,
                                            uint64_t fills,
                                            const ::risk_otr_config_t &cfg,
                                            bool is_cancel,
                                            bool is_reduce_only) noexcept {
    uint8_t allowed = 0;
    const ::risk_status_t st = ::risk_check_otr(
        order_messages, fills, &cfg, is_cancel ? 1u : 0u, is_reduce_only ? 1u : 0u, &allowed);
    if (st != RISK_STATUS_OK) {
        return Status{st};
    }
    return allowed != 0;
}

/// Move-only RAII wrapper over `risk_dense_scenario_cache_t*`.
class DenseScenarioCache final {
public:
    DenseScenarioCache() noexcept = default;
    explicit DenseScenarioCache(::risk_dense_scenario_cache_t *ptr) noexcept : ptr_(ptr) {}
    ~DenseScenarioCache() noexcept { reset(); }

    DenseScenarioCache(const DenseScenarioCache &) = delete;
    DenseScenarioCache &operator=(const DenseScenarioCache &) = delete;

    DenseScenarioCache(DenseScenarioCache &&other) noexcept
        : ptr_(std::exchange(other.ptr_, nullptr)) {}
    DenseScenarioCache &operator=(DenseScenarioCache &&other) noexcept {
        if (this != &other) {
            reset();
            ptr_ = std::exchange(other.ptr_, nullptr);
        }
        return *this;
    }

    [[nodiscard]] static Result<DenseScenarioCache> create(
        const ::risk_dense_scenario_config_t &cfg) noexcept {
        ::risk_dense_scenario_cache_t *raw = nullptr;
        const ::risk_status_t st = ::risk_dense_scenario_cache_create(&cfg, &raw);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return DenseScenarioCache{raw};
    }

    void reset(::risk_dense_scenario_cache_t *ptr = nullptr) noexcept {
        if (ptr_ != nullptr) {
            ::risk_dense_scenario_cache_destroy(ptr_);
        }
        ptr_ = ptr;
    }

    [[nodiscard]] Status reset_slab() noexcept {
        return Status{::risk_dense_scenario_cache_reset(ptr_)};
    }

    [[nodiscard]] Result<size_t> num_scenarios() const noexcept {
        size_t n = 0;
        const ::risk_status_t st = ::risk_dense_scenario_cache_num_scenarios(ptr_, &n);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return n;
    }

    [[nodiscard]] Status apply_leg_delta(const ::risk_i128_t *old_leg,
                                         size_t old_leg_len,
                                         const ::risk_i128_t *new_leg,
                                         size_t new_leg_len) noexcept {
        return Status{::risk_dense_scenario_cache_apply_leg_delta(
            ptr_, old_leg, old_leg_len, new_leg, new_leg_len)};
    }

    [[nodiscard]] Status apply_order_delta(const ::risk_i128_t *old_order_losses,
                                           size_t old_order_losses_len,
                                           I128 old_d_adm,
                                           const ::risk_i128_t *new_order_losses,
                                           size_t new_order_losses_len,
                                           I128 new_d_adm) noexcept {
        return Status{::risk_dense_scenario_cache_apply_order_delta(
            ptr_, old_order_losses, old_order_losses_len, old_d_adm.raw(), new_order_losses,
            new_order_losses_len, new_d_adm.raw())};
    }

    [[nodiscard]] Status set_floors(I128 short_option_floor, I128 linear_floor) noexcept {
        return Status{::risk_dense_scenario_cache_set_floors(
            ptr_, short_option_floor.raw(), linear_floor.raw())};
    }

    [[nodiscard]] Status add_floor_deltas(I128 short_delta, I128 linear_delta) noexcept {
        return Status{::risk_dense_scenario_cache_add_floor_deltas(
            ptr_, short_delta.raw(), linear_delta.raw())};
    }

    [[nodiscard]] Result<I128> current_b() const noexcept {
        ::risk_i128_t out{};
        const ::risk_status_t st = ::risk_dense_scenario_cache_current_b(ptr_, &out);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return I128::from_raw(out);
    }

    [[nodiscard]] Result<I128> evaluate_candidate_delta(const ::risk_i128_t *cand_order_losses,
                                                        size_t cand_order_losses_len,
                                                        I128 cand_d_adm,
                                                        I128 cand_short_floor_delta,
                                                        I128 cand_linear_floor_delta) noexcept {
        ::risk_i128_t out{};
        const ::risk_status_t st = ::risk_dense_scenario_cache_evaluate_candidate_delta(
            ptr_, cand_order_losses, cand_order_losses_len, cand_d_adm.raw(),
            cand_short_floor_delta.raw(), cand_linear_floor_delta.raw(), &out);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return I128::from_raw(out);
    }

    [[nodiscard]] Result<I128> evaluate_portfolio_b(const ::risk_i128_t *leg_losses_by_scenario,
                                                    size_t leg_losses_len,
                                                    const ::risk_i128_t *order_losses_by_scenario,
                                                    size_t order_losses_len,
                                                    const ::risk_i128_t *order_d_adm_terms,
                                                    size_t order_d_adm_len,
                                                    I128 short_option_floor,
                                                    I128 linear_floor) noexcept {
        ::risk_i128_t out{};
        const ::risk_status_t st = ::risk_dense_scenario_cache_evaluate_portfolio_b(
            ptr_, leg_losses_by_scenario, leg_losses_len, order_losses_by_scenario,
            order_losses_len, order_d_adm_terms, order_d_adm_len, short_option_floor.raw(),
            linear_floor.raw(), &out);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return I128::from_raw(out);
    }

    [[nodiscard]] static Result<bool> check_xm3_13b_reducing(I128 order_cost_term,
                                                             I128 b_before,
                                                             I128 b_after) noexcept {
        uint8_t red = 0;
        const ::risk_status_t st = ::risk_dense_scenario_check_xm3_13b_reducing(
            order_cost_term.raw(), b_before.raw(), b_after.raw(), &red);
        if (st != RISK_STATUS_OK) {
            return Status{st};
        }
        return red != 0;
    }

    [[nodiscard]] explicit operator bool() const noexcept { return ptr_ != nullptr; }

private:
    ::risk_dense_scenario_cache_t *ptr_{nullptr};
};

}  // namespace risk

#endif  // RISK_HPP
