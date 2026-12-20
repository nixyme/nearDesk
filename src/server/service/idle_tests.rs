use super::*;
use std::sync::mpsc;
use std::time::{Duration, Instant};

const WATCHDOG: Duration = Duration::from_secs(3);

fn wait_for_idle(sp: &GenericService) {
    let start = Instant::now();
    while sp.0.read().unwrap().idle_worker.is_none() {
        assert!(start.elapsed() < WATCHDOG, "worker failed to park");
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn first_and_later_viewers_wake_the_idle_monitor() {
    let svc = EmptyExtraFieldService::new("monitor-test".into(), true);
    let (tx, rx) = mpsc::channel();
    GenericService::run_worker(
        &svc,
        move |worker| {
            worker.snapshot(|snapshot| {
                assert!(!snapshot.has_subscribes());
                Ok(())
            })?;
            worker.on_unsubscribe(1);
            tx.send(()).unwrap();
            Ok(())
        },
        true,
    );
    for _ in 0..3 {
        wait_for_idle(&svc);
        assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
        svc.on_subscribe(ConnInner::new(1, None, None));
        rx.recv_timeout(WATCHDOG).unwrap();
    }
    wait_for_idle(&svc);
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        svc.join();
        done.send(()).unwrap();
    });
    finished
        .recv_timeout(WATCHDOG)
        .expect("join must wake an idle worker");
}

#[test]
fn subscription_and_shutdown_before_parking_are_not_lost() {
    let svc = EmptyExtraFieldService::new("monitor-test".into(), true);
    svc.on_subscribe(ConnInner::new(2, None, None));
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        svc.wait_while_idle();
        assert!(svc.is_subed(2));
        svc.on_unsubscribe(2);
        svc.join();
        svc.wait_while_idle();
        tx.send(()).unwrap();
    });
    rx.recv_timeout(WATCHDOG).unwrap();
}
