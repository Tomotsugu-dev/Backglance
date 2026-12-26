//! 随机测试：三台设备用 WebDAV 同步，步骤由 `proptest` 随机排，断网、退出、两台同时同步、
//! 用户在网页上删文件，都可能落在任何一个请求上。
//!
//! 一层管一件事，从上往下读：
//!
//! - 本文件：不管步骤怎么排都要成立的事。
//! - [`step`]：可能发生什么，怎么随机生成。
//! - [`world`]：三台设备和一台服务器，照步骤跑，最后检查。
//! - [`device`]：一台设备，同步时一次只走一个请求。
//! - [`downloads`]：一台设备下载过什么，有没有重复。
//!
//! 出错时 `proptest` 会把步骤缩到很短，打印出来，并记进 `proptest-regressions/`，以后每次都先
//! 跑这一组。那个文件要一起提交。
//!
//! 平时用固定的种子，每次跑的步骤都一样。换种子、多跑一些：
//!
//! ```text
//! PROPTEST_RNG_SEED=7 PROPTEST_CASES=5000 cargo test e2e_tests::proptest
//! ```

mod device;
mod downloads;
mod step;
mod world;

use proptest::prelude::*;
use proptest::test_runner::RngSeed;

const DEVICE_IDS: [&str; 3] = ["device-a", "device-b", "device-c"];

proptest! {
    #![proptest_config(config())]

    /// 恢复正常以后，每台设备都有别的设备的全部活动，最后加入的新设备也一样；没变过的文件
    /// 没有下载第二次。
    #[test]
    fn random_steps_lose_nothing_and_download_nothing_twice(
        steps in prop::collection::vec(step::any_step(), 1..40)
    ) {
        let problems = world::run(&steps).problems;
        prop_assert!(problems.is_empty(), "{}", problems.join("\n"));
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 32, ..config() })]

    /// 同样的步骤跑两次，请求完全一样：不然上面那个测试出的错没法重放。
    #[test]
    fn the_same_steps_send_the_same_requests(
        steps in prop::collection::vec(step::any_step(), 1..40)
    ) {
        prop_assert_eq!(world::run(&steps).requests, world::run(&steps).requests);
    }
}

/// 默认配置会读 `PROPTEST_*` 环境变量；没有指定种子时固定一个。
fn config() -> ProptestConfig {
    let mut config = ProptestConfig::default();
    if config.rng_seed == RngSeed::Random {
        config.rng_seed = RngSeed::Fixed(1);
    }
    config
}
