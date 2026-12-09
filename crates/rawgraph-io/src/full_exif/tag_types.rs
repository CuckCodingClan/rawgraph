use exif::Tag;

// Preferred TIFF value type for a *new* EXIF tag (Exif 3.0 tag tables). Kamadak exposes
// names and optional defaults, not the declared types. Present tags always use their on-disk type.
const TYPES: &[(u16, &[Tag])] = &[
    (1, &[Tag::GPSVersionID, Tag::GPSAltitudeRef]),
    (2, &[
        Tag::ImageDescription, Tag::Make, Tag::Model, Tag::Software, Tag::DateTime,
        Tag::Artist, Tag::Copyright, Tag::SpectralSensitivity, Tag::DateTimeOriginal,
        Tag::DateTimeDigitized, Tag::OffsetTime, Tag::OffsetTimeOriginal, Tag::OffsetTimeDigitized,
        Tag::SubSecTime, Tag::SubSecTimeOriginal, Tag::SubSecTimeDigitized, Tag::RelatedSoundFile,
        Tag::ImageUniqueID, Tag::CameraOwnerName, Tag::BodySerialNumber, Tag::LensMake,
        Tag::LensModel, Tag::LensSerialNumber, Tag::GPSLatitudeRef, Tag::GPSLongitudeRef,
        Tag::GPSSatellites, Tag::GPSStatus, Tag::GPSMeasureMode, Tag::GPSSpeedRef, Tag::GPSTrackRef,
        Tag::GPSImgDirectionRef, Tag::GPSMapDatum, Tag::GPSDestLatitudeRef, Tag::GPSDestLongitudeRef,
        Tag::GPSDestBearingRef, Tag::GPSDestDistanceRef, Tag::GPSDateStamp,
        Tag::InteroperabilityIndex, Tag::RelatedImageFileFormat,
    ]),
    (3, &[
        Tag::ResolutionUnit, Tag::ExposureProgram, Tag::PhotographicSensitivity, Tag::SensitivityType,
        Tag::MeteringMode, Tag::LightSource, Tag::Flash, Tag::SubjectArea, Tag::FocalPlaneResolutionUnit,
        Tag::SubjectLocation, Tag::SensingMethod, Tag::CustomRendered, Tag::ExposureMode,
        Tag::WhiteBalance, Tag::FocalLengthIn35mmFilm, Tag::SceneCaptureType, Tag::GainControl,
        Tag::Contrast, Tag::Saturation, Tag::Sharpness, Tag::SubjectDistanceRange,
        Tag::CompositeImage, Tag::SourceImageNumberOfCompositeImage, Tag::GPSDifferential,
    ]),
    (4, &[
        Tag::StandardOutputSensitivity, Tag::RecommendedExposureIndex, Tag::ISOSpeed,
        Tag::ISOSpeedLatitudeyyy, Tag::ISOSpeedLatitudezzz, Tag::RelatedImageWidth, Tag::RelatedImageLength,
    ]),
    (5, &[
        Tag::XResolution, Tag::YResolution, Tag::ExposureTime, Tag::FNumber, Tag::CompressedBitsPerPixel,
        Tag::ApertureValue, Tag::MaxApertureValue, Tag::SubjectDistance, Tag::FocalLength,
        Tag::Humidity, Tag::Pressure, Tag::Acceleration, Tag::FlashEnergy, Tag::FocalPlaneXResolution,
        Tag::FocalPlaneYResolution, Tag::ExposureIndex, Tag::DigitalZoomRatio, Tag::LensSpecification,
        Tag::Gamma, Tag::GPSLatitude, Tag::GPSLongitude, Tag::GPSAltitude, Tag::GPSTimeStamp,
        Tag::GPSDOP, Tag::GPSSpeed, Tag::GPSTrack, Tag::GPSImgDirection, Tag::GPSDestLatitude,
        Tag::GPSDestLongitude, Tag::GPSDestBearing, Tag::GPSDestDistance, Tag::GPSHPositioningError,
    ]),
    (7, &[
        Tag::OECF, Tag::ExifVersion, Tag::ComponentsConfiguration, Tag::UserComment,
        Tag::FlashpixVersion, Tag::SpatialFrequencyResponse, Tag::FileSource, Tag::SceneType,
        Tag::CFAPattern, Tag::DeviceSettingDescription, Tag::SourceExposureTimesOfCompositeImage,
        Tag::GPSProcessingMethod, Tag::GPSAreaInformation, Tag::InteroperabilityVersion,
    ]),
    (10, &[
        Tag::ShutterSpeedValue, Tag::BrightnessValue, Tag::ExposureBiasValue, Tag::Temperature,
        Tag::WaterDepth, Tag::CameraElevationAngle,
    ]),
];

pub(super) fn known_tag(name: &str) -> Option<(Tag, u16)> {
    TYPES.iter().find_map(|&(typ, tags)| {
        tags.iter().find(|tag| tag.to_string().eq_ignore_ascii_case(name)).map(|&tag| (tag, typ))
    })
}
