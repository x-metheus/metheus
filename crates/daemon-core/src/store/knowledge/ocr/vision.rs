//! Apple Vision requests are local to a single blocking worker invocation.

use anyhow::{Context, Result, anyhow};
use objc2::{AnyThread, available, rc::autoreleasepool};
use objc2_foundation::{NSArray, NSData, NSDictionary, NSString};
use objc2_vision::{
    VNImageRequestHandler, VNRecognizeTextRequest, VNRequest, VNRequestTextRecognitionLevel,
};

const LANGUAGES: [&str; 3] = ["zh-Hans", "zh-Hant", "en-US"];

pub(super) fn available() -> bool {
    if !available!(macos = 13.0) {
        return false;
    }
    autoreleasepool(|_| {
        let request = VNRecognizeTextRequest::new();
        request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
        // SAFETY: The macOS version check guarantees this instance selector
        // exists. The request is initialized and confined to this thread.
        let supported = unsafe { request.supportedRecognitionLanguagesAndReturnError() };
        supported.is_ok_and(|languages| {
            LANGUAGES
                .iter()
                .all(|tag| languages.containsObject(&NSString::from_str(tag)))
        })
    })
}

pub(super) fn recognize(bytes: &[u8]) -> Result<String> {
    autoreleasepool(|_| {
        let request = VNRecognizeTextRequest::new();
        request.setRecognitionLevel(VNRequestTextRecognitionLevel::Accurate);
        request.setRecognitionLanguages(&NSArray::from_retained_slice(
            &LANGUAGES.map(NSString::from_str),
        ));
        let handler = VNImageRequestHandler::initWithData_options(
            VNImageRequestHandler::alloc(),
            &NSData::with_bytes(bytes),
            &NSDictionary::new(),
        );
        handler
            .performRequests_error(&NSArray::<VNRequest>::from_slice(&[&request]))
            .map_err(|_| anyhow!("Vision recognition failed"))?;
        let observations = request.results().context("missing Vision results")?;
        Ok(observations
            .iter()
            .filter_map(|observation| observation.topCandidates(1).firstObject())
            .map(|candidate| candidate.string().to_string())
            .collect::<Vec<_>>()
            .join("\n"))
    })
}
