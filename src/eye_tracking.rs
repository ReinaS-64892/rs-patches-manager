//! Samples the OpenXR headless gaze action without driving the compositor frame loop.
use std::io;
use std::ptr;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use openxr::{self as xr, sys};

use crate::gaze::EyePositions;

const SAMPLE_PERIOD: Duration = Duration::from_millis(8);
const RETRY_PERIOD: Duration = Duration::from_secs(2);
const MAX_SAMPLE_AGE: Duration = Duration::from_millis(100);
const STEREO: xr::ViewConfigurationType = xr::ViewConfigurationType::PRIMARY_STEREO;
type TrackingError = Box<dyn std::error::Error>;

struct Reading {
    time: Instant,
    eyes: EyePositions,
}

pub struct EyeTracker {
    latest: Arc<Mutex<Option<Reading>>>,
    // Closing the channel stops the reader. Keep runtime calls and teardown off
    // the writer thread so a stalled runtime cannot delay the GAZ2 heartbeat.
    _stop: mpsc::Sender<()>,
}

impl EyeTracker {
    pub fn start() -> io::Result<Self> {
        let (stop, wait) = mpsc::channel();
        let latest = Arc::new(Mutex::new(None));
        let output = Arc::clone(&latest);
        thread::Builder::new()
            .name("openxr-eye-tracking".into())
            .spawn(move || run(wait, &output))?;
        Ok(Self {
            latest,
            _stop: stop,
        })
    }

    pub fn positions(&self) -> Option<EyePositions> {
        self.latest
            .lock()
            .unwrap()
            .as_ref()
            .filter(|reading| reading.time.elapsed() < MAX_SAMPLE_AGE)
            .map(|reading| reading.eyes)
    }
}

fn run(wait: mpsc::Receiver<()>, output: &Mutex<Option<Reading>>) {
    let mut session = None;
    let mut last_error = None;
    loop {
        let time = Instant::now();
        let sample = match &mut session {
            Some(tracking) => TrackingSession::sample(tracking),
            None => TrackingSession::open().and_then(|mut tracking| {
                let sample = tracking.sample()?;
                session = Some(tracking);
                Ok(sample)
            }),
        };
        let delay = match sample {
            Ok(eyes) => {
                *output.lock().unwrap() = eyes.map(|eyes| Reading { time, eyes });
                last_error = None;
                SAMPLE_PERIOD
            }
            Err(error) => {
                *output.lock().unwrap() = None;
                session = None;
                let message = error.to_string();
                if last_error.as_ref() != Some(&message) {
                    eprintln!("OpenXR eye tracking: {message}");
                    last_error = Some(message);
                }
                RETRY_PERIOD
            }
        };
        if wait.recv_timeout(delay.saturating_sub(time.elapsed()))
            != Err(mpsc::RecvTimeoutError::Timeout)
        {
            break;
        }
    }
}

struct TrackingSession {
    gaze: xr::Space,
    view: xr::Space,
    session: xr::Session<xr::Headless>,
    action: xr::Action<xr::Posef>,
    actions: xr::ActionSet,
    instance: xr::Instance,
    event: xr::EventDataBuffer,
    state: xr::SessionState,
}

impl TrackingSession {
    fn open() -> Result<Self, TrackingError> {
        // SAFETY: Load the platform's OpenXR loader using its public ABI.
        let entry = unsafe { xr::Entry::load(&()) }?;
        let supported = entry.enumerate_extensions()?;
        for (present, name) in [
            (supported.mnd_headless, "XR_MND_headless"),
            (
                supported.ext_eye_gaze_interaction,
                "XR_EXT_eye_gaze_interaction",
            ),
            (
                supported.khr_convert_timespec_time,
                "XR_KHR_convert_timespec_time",
            ),
        ] {
            if !present {
                return Err(format!("{name} is unavailable").into());
            }
        }
        let mut extensions = xr::ExtensionSet::default();
        extensions.mnd_headless = true;
        extensions.ext_eye_gaze_interaction = true;
        extensions.khr_convert_timespec_time = true;
        let instance = entry.create_instance(
            &xr::ApplicationInfo {
                application_name: "RS Patches Manager",
                api_version: xr::Version::new(1, 0, 0),
                ..xr::ApplicationInfo::default()
            },
            &extensions,
            &[],
            &(),
        )?;
        let system = instance.system(xr::FormFactor::HEAD_MOUNTED_DISPLAY)?;
        let mut eye = sys::SystemEyeGazeInteractionPropertiesEXT::out(ptr::null_mut());
        let mut properties = sys::SystemProperties::out(eye.as_mut_ptr().cast());
        // SAFETY: Both outputs have the required type tags and stay alive for the call.
        unsafe {
            xr_success((instance.fp().get_system_properties)(
                instance.as_raw(),
                system,
                properties.as_mut_ptr(),
            ))?;
            if !bool::from(eye.assume_init().supports_eye_gaze_interaction) {
                return Err("the headset does not expose gaze tracking".into());
            }
        }
        let actions = instance.create_action_set("eye_tracking", "Eye tracking", 0)?;
        let action = actions.create_action::<xr::Posef>("gaze", "Gaze", &[])?;
        let profile = instance.string_to_path("/interaction_profiles/ext/eye_gaze_interaction")?;
        let pose = instance.string_to_path("/user/eyes_ext/input/gaze_ext/pose")?;
        instance
            .suggest_interaction_profile_bindings(profile, &[xr::Binding::new(&action, pose)])?;
        // SAFETY: XR_MND_headless is enabled. No graphics device or binding is used.
        let (session, _, _) = unsafe {
            instance.create_session::<xr::Headless>(system, &xr::headless::SessionCreateInfo {})
        }?;
        session.attach_action_sets(&[&actions])?;
        let gaze = action.create_space(&session, xr::Path::NULL, xr::Posef::IDENTITY)?;
        let view =
            session.create_reference_space(xr::ReferenceSpaceType::VIEW, xr::Posef::IDENTITY)?;
        Ok(Self {
            gaze,
            view,
            session,
            action,
            actions,
            instance,
            event: xr::EventDataBuffer::new(),
            state: xr::SessionState::UNKNOWN,
        })
    }

    fn sample(&mut self) -> Result<Option<EyePositions>, TrackingError> {
        while let Some(event) = self.instance.poll_event(&mut self.event)? {
            match event {
                xr::Event::InstanceLossPending(_) => return Err("OpenXR instance lost".into()),
                xr::Event::SessionStateChanged(event)
                    if event.session() == self.session.as_raw() =>
                {
                    self.state = event.state();
                    match self.state {
                        xr::SessionState::READY => xr_success(self.session.begin(STEREO)?)?,
                        xr::SessionState::STOPPING => xr_success(self.session.end()?)?,
                        xr::SessionState::EXITING | xr::SessionState::LOSS_PENDING => {
                            return Err("OpenXR session ended".into());
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        if self.state != xr::SessionState::FOCUSED {
            return Ok(None);
        }

        let active = sys::ActiveActionSet {
            action_set: self.actions.as_raw(),
            subaction_path: xr::Path::NULL,
        };
        let sync = sys::ActionsSyncInfo {
            ty: sys::ActionsSyncInfo::TYPE,
            next: ptr::null(),
            count_active_action_sets: 1,
            active_action_sets: &active,
        };
        // SAFETY: The action set is attached to this session and the action array outlives the call.
        let result = unsafe { (self.instance.fp().sync_actions)(self.session.as_raw(), &sync) };
        if result == sys::Result::SESSION_NOT_FOCUSED {
            return Ok(None);
        }
        xr_success(result)?;
        if !self.action.is_active(&self.session, xr::Path::NULL)? {
            return Ok(None);
        }

        let now = self.instance.now()?;
        let mut time = sys::EyeGazeSampleTimeEXT {
            ty: sys::EyeGazeSampleTimeEXT::TYPE,
            next: ptr::null_mut(),
            time: xr::Time::from_nanos(0),
        };
        let mut location = sys::SpaceLocation::out(ptr::from_mut(&mut time).cast());
        // SAFETY: Both spaces are alive and belong to this session. The gaze-time
        // output is enabled by XR_EXT_eye_gaze_interaction and remains in scope.
        let location = unsafe {
            xr_success((self.instance.fp().locate_space)(
                self.gaze.as_raw(),
                self.view.as_raw(),
                now,
                location.as_mut_ptr(),
            ))?;
            location.assume_init()
        };
        let valid =
            xr::SpaceLocationFlags::ORIENTATION_VALID | xr::SpaceLocationFlags::ORIENTATION_TRACKED;
        if !location.location_flags.contains(valid) || !sample_is_current(now, time.time) {
            return Ok(None);
        }
        let (flags, views) = self.session.locate_views(STEREO, now, &self.view)?;
        let [left, right] = views.as_slice() else {
            return Ok(None);
        };
        if !flags.contains(xr::ViewStateFlags::ORIENTATION_VALID) {
            return Ok(None);
        }
        Ok(project(location.pose.orientation, [left, right]))
    }
}

fn xr_success(result: sys::Result) -> xr::Result<()> {
    if result == sys::Result::SUCCESS {
        Ok(())
    } else {
        Err(result)
    }
}

fn sample_is_current(now: xr::Time, sample: xr::Time) -> bool {
    let sample = sample.as_nanos();
    // Zero is the extension's sentinel for runtimes that do not report sample time.
    sample == 0
        || (0..=MAX_SAMPLE_AGE.as_nanos() as i64).contains(&now.as_nanos().saturating_sub(sample))
}

// The extension gives a combined gaze ray. Project its direction into each
// eye's VIEW-space rotation and FOV, assuming distant fixation.
fn project(gaze: xr::Quaternionf, views: [&xr::View; 2]) -> Option<EyePositions> {
    let direction = rotate(gaze, [0.0, 0.0, -1.0])?;
    let mut eyes = [[0.0; 2]; 2];
    for (eye, view) in eyes.iter_mut().zip(views) {
        let xr::Quaternionf { x, y, z, w } = view.pose.orientation;
        let [x, y, z] = rotate(
            xr::Quaternionf {
                x: -x,
                y: -y,
                z: -z,
                w,
            },
            direction,
        )?;
        let fov = view.fov;
        let angles = [
            fov.angle_left,
            fov.angle_right,
            fov.angle_down,
            fov.angle_up,
        ];
        if z >= -0.00001
            || !angles
                .into_iter()
                .all(|a| a.abs() < std::f32::consts::FRAC_PI_2)
        {
            return None;
        }
        let [left, right, down, up] = angles.map(f32::tan);
        if right - left < 0.00001 || up - down < 0.00001 {
            return None;
        }
        *eye = [
            ((x / -z - left) / (right - left)).clamp(0.0, 1.0),
            ((up - y / -z) / (up - down)).clamp(0.0, 1.0),
        ];
    }
    Some(eyes)
}

fn rotate(q: xr::Quaternionf, [x, y, z]: [f32; 3]) -> Option<[f32; 3]> {
    let length_sq = q.x * q.x + q.y * q.y + q.z * q.z + q.w * q.w;
    if !(0.99..1.01).contains(&length_sq) {
        return None;
    }
    let a = 2.0 * (q.y * z - q.z * y);
    let b = 2.0 * (q.z * x - q.x * z);
    let c = 2.0 * (q.x * y - q.y * x);
    Some([
        x + q.w * a + q.y * c - q.z * b,
        y + q.w * b + q.z * a - q.x * c,
        z + q.w * c + q.x * b - q.y * a,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_a_combined_ray_through_each_eyes_fov() {
        use std::f32::consts::FRAC_PI_4;
        let left = xr::View {
            pose: xr::Posef::IDENTITY,
            fov: xr::Fovf {
                angle_left: -FRAC_PI_4,
                angle_right: FRAC_PI_4,
                angle_up: FRAC_PI_4,
                angle_down: -FRAC_PI_4,
            },
        };
        let right = xr::View {
            fov: xr::Fovf {
                angle_left: -0.5_f32.atan(),
                ..left.fov
            },
            ..left
        };
        let eyes = project(xr::Posef::IDENTITY.orientation, [&left, &right]).unwrap();
        assert_eq!(eyes[0], [0.5, 0.5]);
        assert!((eyes[1][0] - 1.0 / 3.0).abs() < 1e-5);
        assert_eq!(eyes[1][1], 0.5);
        let backwards = xr::Quaternionf {
            x: 0.0,
            y: 1.0,
            z: 0.0,
            w: 0.0,
        };
        assert!(project(backwards, [&left, &right]).is_none());
    }

    #[test]
    fn rejects_stale_and_future_gaze_samples() {
        let now = xr::Time::from_nanos(1_000_000_000);
        assert!(sample_is_current(now, xr::Time::from_nanos(0)));
        assert!(sample_is_current(now, xr::Time::from_nanos(920_000_000)));
        assert!(!sample_is_current(now, xr::Time::from_nanos(890_000_000)));
        assert!(!sample_is_current(now, xr::Time::from_nanos(1_010_000_000)));
    }
}
