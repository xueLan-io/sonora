//! ASIO drivers own a dedicated STA. Negotiate before allocating the engine rings.
use super::{
    device_session::choose_session_rate,
    output_stats::{OutputError, OutputStats},
};
use maolan_asio::{
    driver::Driver,
    stream::{event, StreamConfig},
};
use std::{
    sync::{mpsc, Arc},
    thread,
    time::Duration,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
};

type Render = Box<dyn FnMut(&mut [f32]) + Send>;
pub struct Session {
    tx: mpsc::Sender<Render>,
    ready: mpsc::Receiver<Result<u32, String>>,
    worker: Option<thread::JoinHandle<()>>,
    pub rate: u32,
}

impl Drop for Session {
    fn drop(&mut self) {
        // Disconnect both startup and running workers before joining.
        let (dummy, _) = mpsc::channel();
        drop(std::mem::replace(&mut self.tx, dummy));
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn split(samples: &[f32], channel: usize, output: &mut [f32]) {
    for (dst, frame) in output.iter_mut().zip(samples.chunks_exact(2)) {
        *dst = frame[channel];
    }
}

impl Session {
    pub fn prepare(
        name: &str,
        desired: u32,
        errors: mpsc::Sender<OutputError>,
        stats: Arc<OutputStats>,
    ) -> Result<Self, String> {
        let name = name.to_owned();
        let (tx, rx) = mpsc::channel::<Render>();
        let (reply, ready) = mpsc::channel();
        let worker=thread::Builder::new().name("sonora-asio".into()).spawn(move ||{
            let run=|| -> Result<(),Box<dyn std::error::Error>> {
                let guard=maolan_asio::com::initialize().map_err(|hr|format!("COM {hr:?}"))?;
                let info=maolan_asio::drivers()?.into_iter().find(|d| d.name==name).ok_or("未找到所选驱动")?;
                let mut driver=Driver::open(&info,&guard)?;
                if driver.channels()?.1<2 {return Err("需要两个输出声道".into())}
                let rate=choose_session_rate(true,desired,|hz|driver.can_sample_rate(hz as f64));
                if !driver.can_sample_rate(rate as f64){return Err("驱动不支持可用采样率".into())}
                if driver.sample_rate()? != rate as f64 {driver.set_sample_rate(rate as f64)?;}
                if driver.sample_rate()? != rate as f64 {return Err("驱动采样率不匹配".into())}
                let size=driver.buffer_sizes()?.preferred;
                if !(1..=65536).contains(&size){return Err("无效的驱动缓冲大小".into())}
                let config=StreamConfig{sample_rate:rate as f64,buffer_size:size as usize,num_inputs:0,num_outputs:2};
                reply.send(Ok(rate))?;
                let Ok(mut render)=rx.recv() else{return Ok(())};
                let mut samples=vec![0.0;size as usize*2];
                let mut stream=driver.stream(&config,move |mut ctx|{
                    let Some(buf)=samples.get_mut(..ctx.frames()*2) else {
                        for ch in 0..2 {ctx.output(ch).fill(0.0);}
                        return;
                    };
                    render(buf);
                    for ch in 0..2 {split(buf,ch,ctx.output(ch));}
                })?;
                stream.start()?;
                stats.update(serde_json::json!({"state":"running","mode":"asio","buffer_frames":stream.buffer_size,"bit_perfect":false}));
                reply.send(Ok(rate))?;
                while let Err(mpsc::RecvTimeoutError::Timeout)=rx.recv_timeout(Duration::from_millis(20)){
                    let mut msg=MSG::default();
                    // SAFETY: only dispatch messages from this driver's STA.
                    unsafe{while PeekMessageW(&mut msg,None,0,0,PM_REMOVE).as_bool(){
                        let _=TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }}
                    let events=stream.take_events();
                    if events & (event::RESET_REQUESTED|event::BUFFER_SIZE_CHANGED)!=0 ||
                       (events & event::SAMPLE_RATE_CHANGED!=0 && stream.current_sample_rate()!=rate as f64){
                        let _=errors.send(OutputError{session_id:stats.id,message:"ASIO 驱动请求重新连接".into()});
                        break;
                    }
                }
                Ok(())
            };
            if let Err(e)=run(){let _=reply.send(Err(format!("ASIO · {name} 打开失败：{e}")));}
        }).map_err(|e|e.to_string())?;
        let mut session = Self {
            tx,
            ready,
            worker: Some(worker),
            rate: 0,
        };
        session.rate = session.wait()?;
        Ok(session)
    }
    fn wait(&self) -> Result<u32, String> {
        self.ready.recv().map_err(|_| "ASIO 驱动线程已退出".to_string())?
    }
    pub fn start(self, render: Render) -> Result<Self, String> {
        self.tx.send(render).map_err(|_| "ASIO 驱动已断开".to_string())?;
        self.wait()?;
        Ok(self)
    }
}

#[test]
fn missing_driver_returns_error_without_opening_default() {
    let (errors, _) = mpsc::channel();
    let result = Session::prepare("Sonora-missing-driver-91ff54", 48000, errors, OutputStats::new(None,true));
    assert!(matches!(result, Err(e) if e.contains("ASIO")));
}

#[test]
fn separates_stereo_frames() {
    let mut out = [0.; 2];
    for ch in 0..2 {
        split(&[0.25, -0.25, 0.75, -0.75], ch, &mut out);
        assert_eq!(out, [[0.25, 0.75], [-0.25, -0.75]][ch]);
    }
}
