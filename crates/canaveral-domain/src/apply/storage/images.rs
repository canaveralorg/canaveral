//! Image pin custody. Storage keeps which images a permanent service
//! generation is pinned to. Whether a registry may be used is Container
//! policy and stays with the remote service owner.

use super::*;

/// The images pinned for `generation` of `object`, if that generation has
/// been resolved.
pub(in crate::apply) fn pinned_images(
    reader: &impl Reader,
    object: Object,
    generation: Version,
) -> StorageResult<Option<ServiceImages>> {
    match reader.get(&RecordKey::PinnedServiceImages(object))? {
        Some(Record::PinnedServiceImages(value)) if value.generation == generation => {
            Ok(Some(value.images))
        }
        Some(Record::PinnedServiceImages(_)) | None => Ok(None),
        _ => Err(StoreError::Corrupt),
    }
}

/// Pins `images` for `generation` of `object`.
pub(in crate::apply) fn pin_images(
    plan: &mut Plan,
    object: Object,
    generation: Version,
    images: ServiceImages,
) {
    plan.put(
        RecordKey::PinnedServiceImages(object),
        Record::PinnedServiceImages(PinnedServiceImages { generation, images }),
    );
}

/// Forgets the image pin of a deleted `object`.
pub(in crate::apply) fn forget_images(plan: &mut Plan, object: Object) {
    plan.put(RecordKey::PinnedServiceImages(object), Record::Pruned);
}
