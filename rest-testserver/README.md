# REST Testserver

This folder contains a FastAPI server that will be used to test the wand for predictive
labeling via REST.

## Augmentation API

An augmentation server lets RV Image show augmented versions of the current image and its
annotations in a separate, read-only window. Types are in `rvimage.collection_types`.

* `GET /augmentations` returns a list of `AugmentationStep`, i.e., `name`, `description`,
  and `parameters` as Pydantic model instance whose values are the defaults shown in
  RV Image. They are serialized in the same tagged and categorized format as
  `GET /parameters`.
* `POST /augment` with an `InputAugmentationData` JSON body, i.e.,
  * `image`: the current image as base64 encoded png,
  * `annotations`: `InputAnnotationData` as for `POST /predict`,
  * `pipeline`: the `AugmentationStep`s checked in RV Image with the parameters set by the
    user, in the order to be applied. Use `AugmentationStep.parameters_as` to get the
    parameters as model,
  * `seed`: optional, makes random augmentations reproducible.

  The response is `OutputAugmentationData`, i.e., the augmented image as base64 encoded png
  together with the annotations transformed accordingly, use
  `OutputAugmentationData.from_rgbarray`. Category indices refer to the label info of the
  request.

The stub offers `hflip` with probability `p`, `brightness` with a random factor, and `noise`. All
of them depend on the seed. Run it with
```
uv run uvicorn run:app --port 8000
```