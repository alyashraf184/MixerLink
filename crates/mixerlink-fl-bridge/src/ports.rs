//! The two virtual MIDI ports.

use midir::{Ignore, MidiInput, MidiInputConnection, MidiOutput, MidiOutputConnection};
use thiserror::Error;

/// MixerLink writes here, FL Studio reads.
pub const TO_FL: &str = "MixerLink-ToFL";
/// FL Studio writes here, MixerLink reads.
pub const FROM_FL: &str = "MixerLink-FromFL";

const CLIENT_NAME: &str = "MixerLink";

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum BridgeError {
    #[error("the MIDI port {0} does not exist")]
    PortMissing(&'static str),
    #[error("the MIDI port {0} is used by another program")]
    PortBusy(&'static str),
    #[error("Windows MIDI reported a problem: {0}")]
    Midi(String),
}

/// Why a MIDI keyboard cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum KeyboardError {
    #[error("the MIDI keyboard is not plugged in")]
    Missing,
    #[error("the MIDI keyboard is used by another program")]
    Busy,
}

/// Names of all MIDI ports on this computer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PortList {
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
}

impl PortList {
    /// Whether both MixerLink ports exist.
    #[must_use]
    pub fn has_mixerlink(&self) -> bool {
        self.outputs.iter().any(|n| n == TO_FL) && self.inputs.iter().any(|n| n == FROM_FL)
    }
}

/// Receives incoming MIDI bytes, possibly on a thread that belongs to Windows.
pub type OnFrame = Box<dyn FnMut(&[u8]) + Send>;

/// Where MIDI comes from and goes to: the real thing, or memory in tests.
///
/// Both calls may block for a moment; the link runs them on a helper thread.
pub trait MidiPorts: Send + Sync + 'static {
    fn list(&self) -> Result<PortList, BridgeError>;
    /// Opens both ports. `on_frame` must return quickly; it may get parts of a frame.
    /// Dropping the sink closes both ports.
    fn open(&self, on_frame: OnFrame) -> Result<Box<dyn FrameSink>, BridgeError>;
    /// Listens to a keyboard, by its name in [`PortList::inputs`]. `on_message` gets one
    /// message at a time and must return quickly. Dropping the result closes the keyboard.
    fn open_keyboard(
        &self,
        _name: &str,
        _on_message: OnFrame,
    ) -> Result<Box<dyn Send>, KeyboardError> {
        Err(KeyboardError::Missing)
    }
}

/// Sends complete `F0 ... F7` frames. May block while the driver is busy.
pub trait FrameSink: Send {
    fn send(&mut self, frame: &[u8]) -> Result<(), BridgeError>;
}

/// The real ports, through Windows MIDI.
#[derive(Debug, Default, Clone, Copy)]
pub struct MidirPorts;

struct MidirSink {
    output: MidiOutputConnection,
    // Never read, but dropping it closes the input port.
    _input: MidiInputConnection<()>,
}

impl FrameSink for MidirSink {
    fn send(&mut self, frame: &[u8]) -> Result<(), BridgeError> {
        self.output
            .send(frame)
            .map_err(|e| BridgeError::Midi(e.to_string()))
    }
}

fn input() -> Result<MidiInput, BridgeError> {
    let mut input = MidiInput::new(CLIENT_NAME).map_err(|e| BridgeError::Midi(e.to_string()))?;
    // Keep SysEx, which carries everything we do; skip clock ticks and keep-alives.
    input.ignore(Ignore::TimeAndActiveSense);
    Ok(input)
}

fn output() -> Result<MidiOutput, BridgeError> {
    MidiOutput::new(CLIENT_NAME).map_err(|e| BridgeError::Midi(e.to_string()))
}

impl MidiPorts for MidirPorts {
    fn list(&self) -> Result<PortList, BridgeError> {
        let (input, output) = (input()?, output()?);
        // A port that vanishes while we ask for its name is simply not listed.
        Ok(PortList {
            inputs: input
                .ports()
                .iter()
                .filter_map(|p| input.port_name(p).ok())
                .collect(),
            outputs: output
                .ports()
                .iter()
                .filter_map(|p| output.port_name(p).ok())
                .collect(),
        })
    }

    fn open(&self, mut on_frame: OnFrame) -> Result<Box<dyn FrameSink>, BridgeError> {
        let (input, output) = (input()?, output()?);
        let in_port = input
            .ports()
            .into_iter()
            .find(|p| input.port_name(p).is_ok_and(|n| n == FROM_FL))
            .ok_or(BridgeError::PortMissing(FROM_FL))?;
        let out_port = output
            .ports()
            .into_iter()
            .find(|p| output.port_name(p).is_ok_and(|n| n == TO_FL))
            .ok_or(BridgeError::PortMissing(TO_FL))?;
        // The ports exist, so a failure to open them means somebody else holds them.
        let output = output
            .connect(&out_port, CLIENT_NAME)
            .map_err(|_| BridgeError::PortBusy(TO_FL))?;
        let input = input
            .connect(
                &in_port,
                CLIENT_NAME,
                move |_time, bytes, _| on_frame(bytes),
                (),
            )
            .map_err(|_| BridgeError::PortBusy(FROM_FL))?;
        Ok(Box::new(MidirSink {
            output,
            _input: input,
        }))
    }

    fn open_keyboard(
        &self,
        name: &str,
        mut on_message: OnFrame,
    ) -> Result<Box<dyn Send>, KeyboardError> {
        let mut input = input().map_err(|_| KeyboardError::Missing)?;
        input.ignore(Ignore::All);
        let port = input
            .ports()
            .into_iter()
            .find(|p| input.port_name(p).is_ok_and(|n| n == name))
            .ok_or(KeyboardError::Missing)?;
        let connection = input
            .connect(
                &port,
                CLIENT_NAME,
                move |_time, bytes, _| on_message(bytes),
                (),
            )
            .map_err(|_| KeyboardError::Busy)?;
        Ok(Box::new(connection))
    }
}
