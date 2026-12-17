//! A PS Vita sound output port (sceAudioOut) behind a safe interface, for the game's mixer
//! (`horizon-client-render`'s `audio/vita_output.rs`), whose crate forbids unsafe code.

use vitasdk_sys::{
    SCE_AUDIO_OUT_MODE_STEREO, SCE_AUDIO_OUT_PORT_TYPE_MAIN, SCE_AUDIO_VOLUME_0DB,
    SCE_AUDIO_VOLUME_FLAG_L_CH, SCE_AUDIO_VOLUME_FLAG_R_CH, sceAudioOutOpenPort, sceAudioOutOutput,
    sceAudioOutReleasePort, sceAudioOutSetVolume,
};

/// An open main port of `grain` stereo frames per output; released when dropped.
///
/// The console plays a buffer from where it lies, after `sceAudioOutOutput` has returned: that
/// call only waits for the buffer before. So the port owns two and fills them in turn; the one
/// playing is never written. A single reused buffer was overwritten while it played: crackling.
pub struct Port {
    id: i32,
    grain: usize,
    buffers: [Vec<i16>; 2],
    next: usize,
}

impl Port {
    /// Opens a stereo main port at `rate` Hz taking `grain` frames (a multiple of 64) per
    /// [`Port::output`], at full volume. The error is the system's code.
    pub fn open(grain: usize, rate: u32) -> Result<Self, i32> {
        // SAFETY: plain values for the port's type, length, rate and mode.
        let id = unsafe {
            sceAudioOutOpenPort(
                SCE_AUDIO_OUT_PORT_TYPE_MAIN,
                grain as i32,
                rate as i32,
                SCE_AUDIO_OUT_MODE_STEREO,
            )
        };
        if id < 0 {
            return Err(id);
        }
        let mut volume = [SCE_AUDIO_VOLUME_0DB as i32; 2];
        // SAFETY: the port just opened; two volumes for the two channels named.
        unsafe {
            sceAudioOutSetVolume(
                id,
                SCE_AUDIO_VOLUME_FLAG_L_CH | SCE_AUDIO_VOLUME_FLAG_R_CH,
                volume.as_mut_ptr(),
            );
        }
        Ok(Self {
            id,
            grain,
            buffers: [vec![0; grain * 2], vec![0; grain * 2]],
            next: 0,
        })
    }

    /// Queues `samples` (the port's grain of interleaved stereo frames; fewer are padded with
    /// silence, more are cut), blocking until the hardware has finished the buffer before
    /// last. They are copied into the buffer not playing.
    pub fn output(&mut self, samples: &[i16]) {
        let buffer = &mut self.buffers[self.next];
        let n = samples.len().min(self.grain * 2);
        buffer[..n].copy_from_slice(&samples[..n]);
        buffer[n..].fill(0);
        // SAFETY: the port is open; the buffer holds its grain of frames and stays untouched
        // until the next call has returned (the other buffer is written in between).
        unsafe { sceAudioOutOutput(self.id, buffer.as_ptr().cast()) };
        self.next ^= 1;
    }
}

impl Drop for Port {
    fn drop(&mut self) {
        // SAFETY: the port this value opened. No buffer waits for the last one to finish
        // playing before the port and then the buffers go.
        unsafe {
            sceAudioOutOutput(self.id, core::ptr::null());
            sceAudioOutReleasePort(self.id);
        }
    }
}
