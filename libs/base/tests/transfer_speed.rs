use base::{
    fs::{DataSource, JobType, TransferJob},
    message_proto::{FileEntry, FileTransferBlock, FileTransferSendConfirmRequest},
};
use hbb_common::tokio;
use std::{fs, time::SystemTime};

#[tokio::test]
async fn resumed_prefix_advances_completion_without_inflating_transfer_speed() {
    let timestamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root =
        std::env::temp_dir().join(format!("neardesk-rate-{}-{timestamp}", std::process::id()));
    fs::create_dir(&root).unwrap();
    fs::write(root.join("sample.bin.download"), vec![0; 4096]).unwrap();
    fs::write(root.join("sample.bin.digest"), b"test").unwrap();
    let entry = FileEntry {
        name: "sample.bin".into(),
        ..Default::default()
    };
    let mut job = TransferJob::new_write(
        7,
        JobType::Generic,
        String::new(),
        DataSource::FilePath(root.clone()),
        0,
        false,
        true,
        false,
    )
    .with_files(vec![entry])
    .unwrap();
    let mut resume = FileTransferSendConfirmRequest::new();
    resume.set_offset_blk(4096);
    assert!(job.confirm(&resume).await);
    assert_eq!((job.finished_size(), job.transferred()), (4096, 0));
    job.write(FileTransferBlock {
        id: 7,
        data: vec![1; 64].into(),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!((job.finished_size(), job.transferred()), (4160, 64));
    drop(job);
    fs::remove_dir_all(root).unwrap();
}
