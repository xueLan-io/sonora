//! Database writes stay off the audio producer thread; a shutdown barrier drains receipts.
use super::EngineCommand;
use crate::db::Db;
use std::sync::{
    mpsc::{self, Sender},
    Arc,
};
pub struct Receipt {
    pub id: String,
    pub event: String,
    pub at: i64,
}
pub enum Message {
    Play(Receipt),
    Flush(Sender<()>),
}
pub fn start(db: Arc<Db>, notices: Sender<EngineCommand>) -> Sender<Message> {
    let (sender, receiver) = mpsc::channel::<Message>();
    std::thread::spawn(move || {
        for message in receiver {
            let receipt = match message {
                Message::Flush(done) => {
                    let _ = done.send(());
                    continue;
                }
                Message::Play(receipt) => receipt,
            };
            let mut failure = None;
            for attempt in 0..3 {
                match db.record_play(&receipt.id, &receipt.event, receipt.at) {
                    Ok(()) => {
                        failure = None;
                        break;
                    }
                    Err(error) => failure = Some(error.to_string()),
                }
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_millis(250));
                }
            }
            if let Some(error) = failure {
                let _=notices.send(EngineCommand::StatisticsNotice(format!("播放正常，但收听统计写入失败；已落盘的记录将在下次启动恢复，磁盘写入完全失败的记录无法保留：{error}")));
            }
        }
    });
    sender
}
