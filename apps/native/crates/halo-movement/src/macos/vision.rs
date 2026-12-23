use objc2::{AnyThread, ClassType};
use objc2_core_media::CMSampleBuffer;
use objc2_foundation::{NSArray, NSDictionary};
use objc2_vision::{
    VNDetectHumanBodyPoseRequest, VNHumanBodyPoseObservation, VNHumanBodyPoseObservationJointName,
    VNHumanBodyPoseObservationJointNameLeftShoulder, VNHumanBodyPoseObservationJointNameLeftWrist,
    VNHumanBodyPoseObservationJointNameRightShoulder,
    VNHumanBodyPoseObservationJointNameRightWrist, VNImageRequestHandler,
};

use crate::{CameraError, Landmark, Pose};

/// Vision consumes the borrowed in-memory sample synchronously on the delegate queue.
pub(super) fn detect(sample: &CMSampleBuffer) -> Result<Pose, CameraError> {
    // SAFETY: The delegate supplies a ready video sample valid for the callback.
    // The handler, requests, and observations stay on this callback's queue.
    unsafe {
        let request = VNDetectHumanBodyPoseRequest::new();
        let handler = VNImageRequestHandler::initWithCMSampleBuffer_options(
            VNImageRequestHandler::alloc(),
            sample,
            &NSDictionary::new(),
        );
        handler
            .performRequests_error(&NSArray::from_slice(&[request.as_super().as_super()]))
            .map_err(|_| CameraError::PoseInference)?;

        // Vision can return multiple people. Pause rather than feed a counter
        // observations that could switch between different people.
        let Some(results) = request.results().filter(|results| results.count() == 1) else {
            return Ok(Pose::default());
        };
        let Some(observation) = results.firstObject() else {
            return Ok(Pose::default());
        };

        Ok(Pose {
            left_shoulder: point(
                &observation,
                VNHumanBodyPoseObservationJointNameLeftShoulder,
            ),
            right_shoulder: point(
                &observation,
                VNHumanBodyPoseObservationJointNameRightShoulder,
            ),
            left_wrist: point(&observation, VNHumanBodyPoseObservationJointNameLeftWrist),
            right_wrist: point(&observation, VNHumanBodyPoseObservationJointNameRightWrist),
        })
    }
}

unsafe fn point(
    observation: &VNHumanBodyPoseObservation,
    name: &VNHumanBodyPoseObservationJointName,
) -> Option<Landmark> {
    // SAFETY: The name is a Vision joint constant and the observation is local to this callback.
    let point = unsafe { observation.recognizedPointForJointName_error(name).ok()? };
    Some(from_vision(
        unsafe { point.location().y },
        f64::from(unsafe { point.confidence() }),
    ))
}

fn from_vision(y: f64, confidence: f64) -> Landmark {
    Landmark {
        y: 1.0 - y,
        confidence,
    }
}

#[cfg(test)]
pub(super) mod tests {
    use objc2_core_foundation::CFRetained;
    use objc2_core_media::{
        CMSampleTimingInfo, CMVideoFormatDescriptionCreateForImageBuffer, kCMTimeInvalid,
        kCMTimeZero,
    };
    use objc2_core_video::{
        CVPixelBufferCreate, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
        CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
        kCVPixelFormatType_32BGRA, kCVReturnSuccess,
    };
    use std::ptr::{self, NonNull};

    use super::*;

    #[test]
    fn vision_uses_top_origin_and_preserves_confidence() {
        assert_eq!(
            from_vision(0.75, 0.875),
            Landmark {
                y: 0.25,
                confidence: 0.875
            }
        );
        assert_eq!(from_vision(0.0, 0.5).y, 1.0);
    }

    pub(in crate::macos) fn black_sample() -> CFRetained<CMSampleBuffer> {
        const WIDTH: usize = 640;
        const HEIGHT: usize = 480;
        let mut pixel = ptr::null_mut();
        let mut format = ptr::null();
        let mut sample = ptr::null_mut();

        // SAFETY: All out pointers are initialized locals, all successful Create
        // results are owned, and the BGRA bytes are written while the buffer is locked.
        unsafe {
            assert_eq!(
                CVPixelBufferCreate(
                    None,
                    WIDTH,
                    HEIGHT,
                    kCVPixelFormatType_32BGRA,
                    None,
                    NonNull::from(&mut pixel),
                ),
                kCVReturnSuccess
            );
            let pixel = CFRetained::from_raw(NonNull::new(pixel).unwrap());
            let flags = CVPixelBufferLockFlags::empty();
            assert_eq!(
                CVPixelBufferLockBaseAddress(&pixel, flags),
                kCVReturnSuccess
            );
            CVPixelBufferGetBaseAddress(&pixel)
                .cast::<u8>()
                .write_bytes(0, CVPixelBufferGetBytesPerRow(&pixel) * HEIGHT);
            assert_eq!(
                CVPixelBufferUnlockBaseAddress(&pixel, flags),
                kCVReturnSuccess
            );

            assert_eq!(
                CMVideoFormatDescriptionCreateForImageBuffer(
                    None,
                    &pixel,
                    NonNull::from(&mut format),
                ),
                0
            );
            let format = CFRetained::from_raw(NonNull::new(format.cast_mut()).unwrap());
            let mut timing = CMSampleTimingInfo {
                duration: kCMTimeInvalid,
                presentationTimeStamp: kCMTimeZero,
                decodeTimeStamp: kCMTimeInvalid,
            };
            assert_eq!(
                CMSampleBuffer::create_ready_with_image_buffer(
                    None,
                    &pixel,
                    &format,
                    NonNull::from(&mut timing),
                    NonNull::from(&mut sample),
                ),
                0
            );
            CFRetained::from_raw(NonNull::new(sample).unwrap())
        }
    }
}
