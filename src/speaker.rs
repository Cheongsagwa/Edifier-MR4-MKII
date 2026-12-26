//! 스피커와의 블루투스 연결 하나를 맡는 스레드. 찾기 → 연결 → 요청 하나씩 처리 → 끊기면 다시.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Devices::Bluetooth::Advertisement::*;
use windows::Devices::Bluetooth::GenericAttributeProfile::*;
use windows::Devices::Bluetooth::{BluetoothCacheMode, BluetoothError, BluetoothLEDevice};
use windows::Foundation::TypedEventHandler;
use windows::Storage::Streams::{DataReader, DataWriter};
use windows::core::GUID;

use crate::protocol::{self as proto, Eq, Frame, Sound, Volume};

const KEEP_ALIVE: Duration = Duration::from_secs(5);
const REPLY: Duration = Duration::from_millis(1500);
const SLOW_SEARCH: Duration = Duration::from_secs(12);
const RETRY: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum Link {
    #[default]
    Searching,
    Connected,
    /// 사용자가 연결을 끊어 둠 (휴대폰 앱을 쓰려고)
    Off,
}

/// 화면에 보일 상태. 보내는 중인 값이 있으면 그 값이 들어 있다 (손잡이가 되튀지 않게)
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Snapshot {
    pub link: Link,
    pub problem: Option<String>,
    pub volume: Option<Volume>,
    pub sound: Option<Sound>,
    pub eq: Option<Eq>,
    pub firmware: Option<String>,
}

pub enum Msg {
    Volume(u8),
    Nudge(i32),
    Mode(u8),
    Eq(Vec<u8>),
    Enable(bool),
    Quit,
    // 블루투스 콜백이 보내는 것
    Frame(Frame),
    Found(u64),
    ScanFailed,
}

pub struct Speaker {
    pub tx: Sender<Msg>,
    thread: Option<JoinHandle<()>>,
}

impl Speaker {
    pub fn start(on_change: impl Fn(Snapshot) + Send + 'static) -> Self {
        let (tx, rx) = channel();
        let mut worker = Worker {
            tx: tx.clone(),
            rx,
            on_change: Box::new(on_change),
            shown: None,
            state: Snapshot::default(),
            want: Want::default(),
            sending: Want::default(),
            enabled: true,
            quit: false,
        };
        let thread = std::thread::spawn(move || worker.run());
        Self { tx, thread: Some(thread) }
    }

    pub fn send(&self, msg: Msg) {
        let _ = self.tx.send(msg);
    }

    /// 연결을 정리하고 끝낸다 (길어야 2초 기다림)
    pub fn stop(&mut self) {
        self.send(Msg::Quit);
        let Some(thread) = self.thread.take() else { return };
        let start = Instant::now();
        while !thread.is_finished() && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// 아직 안 보낸 요청. 같은 종류는 마지막 것만 남는다
#[derive(Default, Clone)]
struct Want {
    volume: Option<u8>,
    mode: Option<u8>,
    eq: Option<Vec<u8>>,
}

struct Worker {
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    on_change: Box<dyn Fn(Snapshot) + Send>,
    shown: Option<Snapshot>,
    state: Snapshot,
    want: Want,
    sending: Want,
    enabled: bool,
    quit: bool,
}

type Result<T> = std::result::Result<T, String>;

const BUSY: &str = "스피커 전원과 다른 기기 연결을 확인하십시오";

fn winerr(e: windows::core::Error) -> String {
    let text = e.message();
    if text.is_empty() { format!("블루투스 오류 {:08X}", e.code().0) } else { text }
}

impl Worker {
    fn run(&mut self) {
        while !self.quit {
            self.state = Snapshot { problem: self.state.problem.take(), ..Default::default() };
            self.want = Want::default();
            self.sending = Want::default();
            if !self.enabled {
                self.state = Snapshot { link: Link::Off, ..Default::default() };
                self.publish();
                match self.rx.recv() {
                    Ok(msg) => drop(self.absorb(msg)),
                    Err(_) => return,
                }
                continue;
            }
            self.publish();
            let result = self.find().and_then(|found| match found {
                Some(address) => self.session(address),
                None => Ok(()),
            });
            self.state.problem = result.err();
            if self.stopped() {
                self.state.problem = None;
                continue;
            }
            self.state = Snapshot { problem: self.state.problem.take(), ..Default::default() };
            self.publish();
            self.wait(RETRY);
        }
    }

    fn stopped(&self) -> bool {
        self.quit || !self.enabled
    }

    fn wait(&mut self, time: Duration) {
        let end = Instant::now() + time;
        while !self.stopped() {
            match self.rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
                Ok(msg) => drop(self.absorb(msg)),
                Err(_) => return,
            }
        }
    }

    /// 상태에 반영하고, 응답이면 그 명령 번호를 돌려준다
    fn absorb(&mut self, msg: Msg) -> Option<u8> {
        let connected = self.state.link == Link::Connected;
        match msg {
            Msg::Enable(on) => self.enabled = on,
            Msg::Quit => self.quit = true,
            Msg::Frame(f) => {
                let s = &mut self.state;
                match f.command {
                    proto::GET_VOLUME => s.volume = proto::volume(&f).or(s.volume),
                    proto::GET_SOUND => s.sound = proto::sound(&f).or(s.sound.take()),
                    proto::GET_EQ => s.eq = proto::eq(&f).or(s.eq.take()),
                    proto::GET_FIRMWARE => s.firmware = proto::firmware(&f),
                    _ => {}
                }
                self.publish();
                return Some(f.command);
            }
            Msg::Volume(v) if connected => self.want_volume(v as i32),
            Msg::Nudge(d) if connected => {
                // 빠르게 여러 번 눌러도 다 더해지게 보내는 중인 값부터 센다
                let base = self.want.volume.or(self.sending.volume).or(self.state.volume.map(|v| v.level));
                if let Some(base) = base {
                    self.want_volume(base as i32 + d);
                }
            }
            Msg::Mode(m) if connected => self.want.mode = Some(m),
            Msg::Eq(gains) if connected => self.want.eq = Some(gains),
            _ => {}
        }
        if connected {
            self.publish();
        }
        None
    }

    fn want_volume(&mut self, level: i32) {
        if let Some(v) = self.state.volume {
            self.want.volume = Some(level.clamp(0, v.max as i32) as u8);
        }
    }

    fn publish(&mut self) {
        let mut s = self.state.clone();
        if let (Some(v), Some(level)) = (&mut s.volume, self.want.volume.or(self.sending.volume)) {
            v.level = level;
        }
        if let (Some(sound), Some(mode)) = (&mut s.sound, self.want.mode.or(self.sending.mode)) {
            sound.mode = mode;
        }
        if let (Some(eq), Some(gains)) = (&mut s.eq, self.want.eq.as_ref().or(self.sending.eq.as_ref())) {
            eq.bands.iter_mut().zip(gains).for_each(|(b, g)| b.gain = *g);
        }
        // 연결이 다 되기 전의 중간 값은 보이지 않는다
        if s.link != Link::Connected {
            s = Snapshot { link: s.link, problem: s.problem, ..Default::default() };
        }
        if self.shown.as_ref() != Some(&s) {
            self.shown = Some(s.clone());
            (self.on_change)(s);
        }
    }

    fn find(&mut self) -> Result<Option<u64>> {
        while self.rx.try_recv().map(|m| self.absorb(m)).is_ok() {}
        if self.stopped() {
            return Ok(None);
        }
        let watcher = BluetoothLEAdvertisementWatcher::new().map_err(winerr)?;
        watcher.SetScanningMode(BluetoothLEScanningMode::Active).map_err(winerr)?;
        let tx = self.tx.clone();
        watcher
            .Received(&TypedEventHandler::new(
                move |_, args: windows::core::Ref<BluetoothLEAdvertisementReceivedEventArgs>| {
                    if let Some(args) = args.as_ref() {
                        let uuids = args.Advertisement()?.ServiceUuids()?;
                        if uuids.into_iter().any(|u| proto::MODELS.iter().any(|m| GUID::from_u128(m.0) == u)) {
                            let _ = tx.send(Msg::Found(args.BluetoothAddress()?));
                        }
                    }
                    Ok(())
                },
            ))
            .map_err(winerr)?;
        let tx = self.tx.clone();
        watcher
            .Stopped(&TypedEventHandler::new(
                move |_, args: windows::core::Ref<BluetoothLEAdvertisementWatcherStoppedEventArgs>| {
                    if let Some(args) = args.as_ref()
                        && args.Error()? != BluetoothError::Success
                    {
                        let _ = tx.send(Msg::ScanFailed);
                    }
                    Ok(())
                },
            ))
            .map_err(winerr)?;
        watcher.Start().map_err(|_| "블루투스가 꺼져 있음".to_string())?;

        let result = loop {
            match self.rx.recv_timeout(SLOW_SEARCH) {
                Ok(Msg::Found(address)) => break Ok(Some(address)),
                Ok(Msg::ScanFailed) => break Err("블루투스가 꺼져 있음".into()),
                Ok(msg) => drop(self.absorb(msg)),
                Err(RecvTimeoutError::Timeout) => {
                    self.state.problem = Some(BUSY.into());
                    self.publish();
                }
                Err(RecvTimeoutError::Disconnected) => break Ok(None),
            }
            if self.stopped() {
                break Ok(None);
            }
        };
        let _ = watcher.Stop();
        result
    }

    fn session(&mut self, address: u64) -> Result<()> {
        let device =
            BluetoothLEDevice::FromBluetoothAddressAsync(address).and_then(|a| a.join()).map_err(winerr)?;
        let session = device
            .BluetoothDeviceId()
            .and_then(|id| GattSession::FromDeviceIdAsync(&id))
            .and_then(|a| a.join())
            .map_err(winerr)?;
        session.SetMaintainConnection(true).map_err(winerr)?;
        let services = device
            .GetGattServicesWithCacheModeAsync(BluetoothCacheMode::Uncached)
            .and_then(|a| a.join())
            .map_err(winerr)?;
        let all: Vec<GattDeviceService> = match services.Status() {
            Ok(GattCommunicationStatus::Success) => services.Services().map_err(winerr)?.into_iter().collect(),
            _ => Vec::new(),
        };
        let result = self.use_services(&all);
        // 서비스를 닫아야 Windows 가 연결을 놓는다
        for s in &all {
            let _ = s.Close();
        }
        let _ = session.Close();
        let _ = device.Close();
        result
    }

    fn use_services(&mut self, all: &[GattDeviceService]) -> Result<()> {
        let service = all
            .iter()
            .find(|s| s.Uuid().is_ok_and(|u| proto::MODELS.iter().any(|m| GUID::from_u128(m.1) == u)))
            .ok_or(BUSY)?;
        let notify = characteristic(service, proto::NOTIFY)?;
        let write = characteristic(service, proto::WRITE)?;
        let tx = self.tx.clone();
        let token = notify
            .ValueChanged(&TypedEventHandler::new(
                move |_, args: windows::core::Ref<GattValueChangedEventArgs>| {
                    if let Some(args) = args.as_ref() {
                        let buffer = args.CharacteristicValue()?;
                        let mut bytes = vec![0; buffer.Length()? as usize];
                        DataReader::FromBuffer(&buffer)?.ReadBytes(&mut bytes)?;
                        for frame in proto::parse(&bytes) {
                            let _ = tx.send(Msg::Frame(frame));
                        }
                    }
                    Ok(())
                },
            ))
            .map_err(winerr)?;
        let status = notify
            .WriteClientCharacteristicConfigurationDescriptorAsync(
                GattClientCharacteristicConfigurationDescriptorValue::Notify,
            )
            .and_then(|a| a.join())
            .map_err(winerr)?;
        if status != GattCommunicationStatus::Success {
            return Err(BUSY.into());
        }
        let result = self.talk(&write);
        let _ = notify.RemoveValueChanged(token);
        result
    }

    fn talk(&mut self, write: &GattCharacteristic) -> Result<()> {
        for query in [proto::GET_VOLUME, proto::GET_SOUND, proto::GET_EQ, proto::GET_FIRMWARE] {
            self.ask(write, query, &proto::packet(query, &[]))?;
        }
        if self.state.volume.is_none() {
            return Err("스피커가 응답하지 않음".into());
        }
        self.state.link = Link::Connected;
        self.state.problem = None;
        self.publish();

        let mut silent = 0;
        let mut last = Instant::now();
        while !self.stopped() {
            let pending = self.want.volume.is_some() || self.want.mode.is_some() || self.want.eq.is_some();
            if pending {
                self.apply(write)?;
                continue;
            }
            let wait = if silent > 0 { Duration::ZERO } else { KEEP_ALIVE.saturating_sub(last.elapsed()) };
            match self.rx.recv_timeout(wait) {
                Ok(msg) => drop(self.absorb(msg)),
                Err(_) => {
                    let alive = self.ask(write, proto::GET_VOLUME, &proto::packet(proto::GET_VOLUME, &[]))?;
                    silent = if alive { 0 } else { silent + 1 };
                    last = Instant::now();
                    if silent == 3 {
                        return Err("스피커와 연결이 끊김".into());
                    }
                }
            }
        }
        Ok(())
    }

    fn apply(&mut self, write: &GattCharacteristic) -> Result<()> {
        self.sending = std::mem::take(&mut self.want);
        let todo = self.sending.clone();
        if let (Some(level), Some(now)) = (todo.volume, self.state.volume)
            && level != now.level
        {
            // 확인 응답이 아니라 바뀐 볼륨 알림까지 기다린다
            self.ask(write, proto::GET_VOLUME, &proto::packet(proto::SET_VOLUME, &[level]))?;
        }
        if let (Some(mode), Some(sound)) = (todo.mode, self.state.sound.clone()) {
            self.ask(write, proto::SET_SOUND, &proto::set_mode(&sound, mode))?;
            self.ask(write, proto::GET_SOUND, &proto::packet(proto::GET_SOUND, &[]))?;
        }
        if let (Some(gains), Some(eq)) = (todo.eq, self.state.eq.clone()) {
            for (band, gain) in eq.bands.iter().zip(gains).filter(|(b, g)| b.gain != *g) {
                self.ask(write, proto::SET_EQ_BAND, &proto::set_band(eq.slot, band, gain))?;
            }
            self.ask(write, proto::GET_EQ, &proto::packet(proto::GET_EQ, &[]))?;
        }
        self.sending = Want::default();
        self.publish();
        Ok(())
    }

    /// 보내고 `reply` 번 응답을 기다린다. 시간 안에 안 오면 false
    fn ask(&mut self, write: &GattCharacteristic, reply: u8, packet: &[u8]) -> Result<bool> {
        let writer = DataWriter::new().map_err(winerr)?;
        writer.WriteBytes(packet).map_err(winerr)?;
        let status = writer
            .DetachBuffer()
            .and_then(|b| write.WriteValueWithOptionAsync(&b, GattWriteOption::WriteWithoutResponse))
            .and_then(|a| a.join())
            .map_err(winerr)?;
        if status != GattCommunicationStatus::Success {
            return Ok(false);
        }
        let end = Instant::now() + REPLY;
        while !self.stopped() {
            match self.rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
                Ok(msg) => {
                    if self.absorb(msg) == Some(reply) {
                        return Ok(true);
                    }
                }
                Err(_) => return Ok(false),
            }
        }
        Ok(false)
    }
}

fn characteristic(service: &GattDeviceService, uuid: u128) -> Result<GattCharacteristic> {
    service
        .GetCharacteristicsForUuidWithCacheModeAsync(GUID::from_u128(uuid), BluetoothCacheMode::Uncached)
        .and_then(|a| a.join())
        .and_then(|r| r.Characteristics())
        .and_then(|c| c.GetAt(0))
        .map_err(|_| BUSY.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// 실제 스피커로 값을 바꿨다가 되돌린다: `cargo test -- --ignored --nocapture`
    #[test]
    #[ignore = "스피커가 필요함"]
    fn live() {
        let now = Arc::new(Mutex::new(Snapshot::default()));
        let (seen, start) = (now.clone(), Instant::now());
        let mut speaker = Speaker::start(move |s| {
            let gains: Option<Vec<u8>> = s.eq.as_ref().map(|e| e.bands.iter().map(|b| b.gain).collect());
            println!("{:>6} {:?} {:?} {:?} {gains:?} {:?}", start.elapsed().as_millis(), s.link,
                s.volume.map(|v| v.level), s.sound.as_ref().map(|s| s.mode), s.problem);
            *seen.lock().unwrap() = s;
        });
        let until = |what: &str, secs: u64, ok: &dyn Fn(&Snapshot) -> bool| {
            let end = Instant::now() + Duration::from_secs(secs);
            while !ok(&now.lock().unwrap()) {
                assert!(Instant::now() < end, "{what}: {:?}", now.lock().unwrap());
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let gains = |s: &Snapshot| s.eq.as_ref().unwrap().bands.iter().map(|b| b.gain).collect::<Vec<_>>();
        // 화면 값은 보내는 중에도 바뀌므로, 다시 연결해서 스피커가 가진 진짜 값을 읽는다
        let reconnect = || {
            speaker.send(Msg::Enable(false));
            until("끊기", 5, &|s| s.link == Link::Off);
            speaker.send(Msg::Enable(true));
            until("다시 연결", 25, &|s| s.link == Link::Connected);
            now.lock().unwrap().clone()
        };
        until("연결", 25, &|s| s.link == Link::Connected);
        let first = now.lock().unwrap().clone();
        let (level, mode, flat) = (first.volume.unwrap().level, first.sound.clone().unwrap().mode, gains(&first));

        let steps = level.min(3);
        (0..steps).for_each(|_| speaker.send(Msg::Nudge(-1)));
        speaker.send(Msg::Mode(2));
        let mut other = flat.clone();
        other[0] = if flat[0] > 0 { flat[0] - 1 } else { 1 };
        other[8] = if flat[8] > 0 { flat[8] - 1 } else { 1 };
        speaker.send(Msg::Eq(other.clone()));
        std::thread::sleep(Duration::from_secs(2));
        let changed = reconnect();

        speaker.send(Msg::Eq(flat.clone()));
        speaker.send(Msg::Mode(mode));
        speaker.send(Msg::Volume(level));
        std::thread::sleep(Duration::from_secs(2));
        let back = reconnect();
        speaker.stop();

        assert_eq!(changed.volume.unwrap().level, level - steps);
        assert_eq!(changed.sound.as_ref().unwrap().mode, 2);
        assert_eq!(changed.sound.as_ref().unwrap().tuning, first.sound.clone().unwrap().tuning);
        assert_eq!(gains(&changed), other);
        assert_eq!(gains(&back), flat);
        assert_eq!((back.volume, back.sound), (first.volume, first.sound));
    }
}
