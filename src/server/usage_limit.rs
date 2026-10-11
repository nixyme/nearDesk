// 需求4：免费版每天累计可用 30 分钟被控时长，收费版完全放开。
//
// 计费口径：只要存在至少一个已授权的远程控制会话，就按墙钟时间累计，并行多个会话
// 不重复计时。计数与持久化都在被控端本地完成，按本地日期滚动清零。收费版通过本地
// 选项 license-type = "pro" 完全放开（真实产品应校验服务端签发的授权，这里用本地
// 开关表达同一接口）。
// 文件传输/端口转发/摄像头/终端会话不计入被控时长。
//
// 策略核心是不碰文件系统与时钟的纯函数（parse/bill/gate），由测试直接驱动证明
// 行为；LocalConfig 读写和 Instant 计时只出现在外层薄封装里。

use hbb_common::{bail, ResultType};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

// 需求02（免费版每天 30 分钟被控时长）自 2026-09-30 起暂时禁用：产品形态未定，
// 限时不应干扰测试与验收。计费、拒绝与测试代码原样保留，改回 false 即整体恢复。
pub const FREE_LIMIT_DISABLED: bool = true;

pub const DAILY_FREE_LIMIT_SECS: u64 = 30 * 60;
const OPTION_LICENSE_TYPE: &str = "license-type";
const OPTION_FREE_USAGE: &str = "free-usage";
const LICENSE_PRO: &str = "pro";
const FLUSH_INTERVAL_SECS: u64 = 30;
// 单次结算的秒数上限：系统休眠醒来后单调时钟仍前进，但休眠期间没有会话在用，
// 不应把这段空闲时间计入当天预算。
const MAX_BILL_AT_ONCE: u64 = 5;

pub const FREE_LIMIT_REACHED: &str =
    "Free version daily limit reached (30 minutes). Upgrade to Pro for unlimited use.";

static ACTIVE_SESSION_COUNT: AtomicIsize = AtomicIsize::new(0);

pub enum Tick {
    Pro,
    Continue,
    Exhausted,
}

// RAII：持有一个远程控制会话的名额，Drop 时归还。活跃数用于 wall-clock 去重，
// 真正的时间结算在 on_second_tick 里做。
pub struct ActiveSessionGuard {
    _priv: (),
}

impl ActiveSessionGuard {
    pub fn new() -> Self {
        ACTIVE_SESSION_COUNT.fetch_add(1, Ordering::SeqCst);
        Self { _priv: () }
    }

    pub fn active_sessions() -> isize {
        ACTIVE_SESSION_COUNT.load(Ordering::SeqCst)
    }
}

impl Default for ActiveSessionGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ActiveSessionGuard {
    fn drop(&mut self) {
        ACTIVE_SESSION_COUNT.fetch_sub(1, Ordering::SeqCst);
    }
}

// ---------- 纯策略核心 ----------

pub(super) fn license_allows(license: &str) -> bool {
    license == LICENSE_PRO
}

// "YYYY-MM-DD,used_secs"；日期长度固定 10，避免把任意字符串当成合法记录。
fn parse_usage(s: &str) -> Option<(String, u64)> {
    let mut it = s.splitn(2, ',');
    let date = it.next()?.trim().to_owned();
    let used = it.next()?.trim().parse::<u64>().ok()?;
    if date.len() != 10 {
        return None;
    }
    Some((date, used))
}

// 结算一次计费，返回 (新记录, 当日累计秒数)。记录日期不是今天时先清零再累计
// （跨天重置预算）；单次结算被夹在 MAX_BILL_AT_ONCE 内（休眠间隙不计费）。
pub(super) fn bill_secs(date_now: &str, record: &str, secs: u64) -> (String, u64) {
    let (rec_date, used) = parse_usage(record).unwrap_or_else(|| (date_now.to_owned(), 0));
    let carried = if rec_date == date_now { used } else { 0 };
    let used = carried + secs.min(MAX_BILL_AT_ONCE);
    (format!("{},{}", date_now, used), used)
}

pub(super) fn budget_exhausted(used: u64, limit_secs: u64) -> bool {
    used >= limit_secs
}

// ---------- 带副作用的外层封装 ----------

struct UsageState {
    record: String,
    flushed_used: u64,
    last_accumulate: Instant,
}

lazy_static::lazy_static! {
    static ref USAGE: Mutex<Option<UsageState>> = Default::default();
}

pub fn is_pro() -> bool {
    license_allows(&hbb_common::config::LocalConfig::get_option(OPTION_LICENSE_TYPE))
}

fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

fn load_state(date: &str) -> UsageState {
    // LocalConfig::get_option 走内存缓存，锁内调用安全。
    let record = hbb_common::config::LocalConfig::get_option(OPTION_FREE_USAGE);
    let (_, used) = bill_secs(date, &record, 0);
    UsageState {
        record,
        flushed_used: used,
        last_accumulate: Instant::now(),
    }
}

fn flush(record: &str) {
    hbb_common::config::LocalConfig::set_option(OPTION_FREE_USAGE.to_owned(), record.to_owned());
}

// 会话建立时调用：收费版直接放行；免费版在当日预算耗尽时拒绝。
pub fn try_start_session() -> ResultType<()> {
    if FREE_LIMIT_DISABLED || is_pro() {
        return Ok(());
    }
    let date = today();
    let mut lock = USAGE.lock().unwrap();
    let state = lock.get_or_insert_with(|| load_state(&date));
    let (_, used) = bill_secs(&date, &state.record, 0);
    if budget_exhausted(used, DAILY_FREE_LIMIT_SECS) {
        bail!("{}", FREE_LIMIT_REACHED);
    }
    // 会话间隔的空闲时间不计费：无活跃会话时重置墙钟起点。
    if ActiveSessionGuard::active_sessions() == 0 {
        state.last_accumulate = Instant::now();
    }
    Ok(())
}

// 由持有 ActiveSessionGuard 的连接每秒调用一次。多个并行会话都调用时，
// 墙钟去重保证同一秒只结算一次（第二次调用 elapsed < 1s，结算 0 秒）。
pub fn on_second_tick() -> Tick {
    if FREE_LIMIT_DISABLED || is_pro() {
        return Tick::Pro;
    }
    let date = today();
    let mut lock = USAGE.lock().unwrap();
    let state = lock.get_or_insert_with(|| load_state(&date));
    let elapsed = state.last_accumulate.elapsed().as_secs();
    state.last_accumulate = Instant::now();
    if elapsed == 0 {
        return Tick::Continue;
    }
    let (record, used) = bill_secs(&date, &state.record, elapsed);
    state.record = record;
    if budget_exhausted(used, DAILY_FREE_LIMIT_SECS) {
        if state.flushed_used != used {
            state.flushed_used = used;
            flush(&state.record);
        }
        return Tick::Exhausted;
    }
    if used >= state.flushed_used + FLUSH_INTERVAL_SECS {
        state.flushed_used = used;
        flush(&state.record);
    }
    Tick::Continue
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: u64 = DAILY_FREE_LIMIT_SECS;

    #[test]
    fn parse_roundtrip() {
        let (d, u) = parse_usage("2026-09-17,1234").unwrap();
        assert_eq!(d, "2026-09-17");
        assert_eq!(u, 1234);
        assert!(parse_usage("").is_none());
        assert!(parse_usage("2026-09-17").is_none());
        assert!(parse_usage("2026-09-17,abc").is_none());
        assert!(parse_usage("garbage,10").is_none());
        assert!(parse_usage(" 2026-09-17 , 30 ").is_some());
    }

    // 需求4核心语义一：免费版每天正好 30 分钟。
    // 逐秒结算 1799 秒后仍未耗尽，第 1800 秒正好触发耗尽。
    #[test]
    fn free_budget_is_30_minutes_per_day() {
        let mut record = String::new();
        for _ in 0..LIMIT - 1 {
            let (r, used) = bill_secs("2026-09-17", &record, 1);
            record = r;
            assert!(!budget_exhausted(used, LIMIT));
        }
        let (record, used) = bill_secs("2026-09-17", &record, 1);
        assert_eq!(used, LIMIT);
        assert!(budget_exhausted(used, LIMIT));
        assert_eq!(record, "2026-09-17,1800");
        // 耗尽后继续结算不再上溢出预算语义
        let (_, used) = bill_secs("2026-09-17", &record, 1);
        assert!(budget_exhausted(used, LIMIT));
    }

    // 需求4核心语义二：第二天预算恢复满额。
    #[test]
    fn daily_rollover_restores_budget() {
        // same-day record carries over; next-day billing restarts from zero
        let (_, used_same_day) = bill_secs("2026-09-17", "2026-09-17,1800", 0);
        assert_eq!(used_same_day, 1800, "same-day usage must carry over");
        let (record, used) = bill_secs("2026-09-18", "2026-09-17,1800", 0);
        assert_eq!(used, 0, "date change must reset usage");
        assert!(!budget_exhausted(used, LIMIT));
        // 第二天从 0 开始按秒重新累计（生产路径每秒结算一次）
        let mut record = record;
        let mut used2 = 0;
        for _ in 0..60 {
            let (r, u) = bill_secs("2026-09-18", &record, 1);
            record = r;
            used2 = u;
        }
        assert_eq!(used2, 60);
        assert_eq!(record, "2026-09-18,60");
    }

    // 需求4核心语义三：收费版完全放开。
    #[test]
    fn pro_license_is_unlimited() {
        assert!(license_allows("pro"));
        assert!(!license_allows(""));
        assert!(!license_allows("free"));
        assert!(!license_allows("PRO"), "exact match, no case folding");
        // 即使免费额度耗尽，pro 判定也不受用量记录影响
        let (_, used) = bill_secs("2026-09-17", "2026-09-17,99999", 0);
        assert!(budget_exhausted(used, LIMIT));
        assert!(license_allows("pro"));
    }

    // 损坏/缺失的用量记录按 0 处理，不会把用户锁死在门外。
    #[test]
    fn corrupt_record_starts_from_zero() {
        for garbage in ["", "garbage", "2026-09-17", "2026-09-17,x"] {
            let (_, used) = bill_secs("2026-09-17", garbage, 0);
            assert_eq!(used, 0, "garbage record {garbage:?}");
        }
    }

    // 系统休眠等大间隙不烧预算：单次结算上限 5 秒。
    #[test]
    fn sleep_gap_is_not_billed() {
        let (_, used) = bill_secs("2026-09-17", "2026-09-17,100", 3600);
        assert_eq!(used, 105);
    }

    // 并行会话 wall-clock 去重：同一秒内的第二次结算（elapsed=0）不增加用量。
    #[test]
    fn parallel_sessions_bill_wall_clock_once() {
        let (record, used) = bill_secs("2026-09-17", "2026-09-17,100", 1);
        assert_eq!(used, 101);
        let (_, used) = bill_secs("2026-09-17", &record, 0);
        assert_eq!(used, 101);
    }
}
