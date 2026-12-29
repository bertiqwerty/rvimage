import json
from typing import Annotated, Any

import numpy as np
from fastapi import (
    FastAPI,
    File,
    Form,
    HTTPException,
    Query,
    Request,
    UploadFile,
    status,
)
from fastapi.exceptions import RequestValidationError
from fastapi.responses import JSONResponse
from loguru import logger
from pydantic import BaseModel, TypeAdapter, model_validator
from rvimage.collection_types import (
    AugmentationStep,
    BboxAnnos,
    BrushAnnos,
    Canvas,
    InputAnnotationData,
    InputAnnotationManyData,
    InputAugmentationData,
    OutputAnnotationData,
    OutputAnnotationManyData,
    OutputAugmentationData,
    ServerResponse,
    ShapeI,
    WandManyMessage,
    categorized_params_from_model,
    untag_params,
)
from rvimage.converters import decode_bytes_into_rgbarray, mask_to_rle, rle_to_mask
from rvimage.domain import BbF, BbI, Point, Poly

app = FastAPI()


@app.exception_handler(RequestValidationError)
async def validation_exception_handler(request: Request, exc: RequestValidationError):
    exc_str = f"{exc}".replace("\n", " ").replace("   ", " ")
    logger.error(exc_str)
    content = {"status_code": 10422, "message": exc_str, "data": None}
    return JSONResponse(
        content=content, status_code=status.HTTP_422_UNPROCESSABLE_ENTITY
    )


@app.get("/ping")
async def ping():
    return "pong"


@app.post("/predict", response_model=OutputAnnotationData)
async def predict(
    image: Annotated[UploadFile, File(...)],
    parameters: Annotated[str, Form(...)],
    input_annotations: Annotated[str, Form(...)],
    zoom_box: Annotated[str, Form(...)],
    active_tool: Annotated[str, Query()],
) -> OutputAnnotationData:
    bytes = await image.read()
    im = decode_bytes_into_rgbarray(bytes)
    print(f"image shape {im.shape}")
    zb = TypeAdapter(BbF | None).validate_json(zoom_box)
    print(zb)
    print(input_annotations)
    data = InputAnnotationData.model_validate_json(input_annotations)
    parameters = json.loads(parameters)
    bbd = data.bbox
    brd = data.brush
    resulting_mask = np.zeros(im.shape[:2], dtype=np.uint8)
    resulting_mask[31:40, 21:30] = 1
    print("bbox from mask")
    bbox_annos = BboxAnnos.from_mask(resulting_mask, 0)
    resulting_mask = np.zeros(im.shape[:2], dtype=np.uint8)
    resulting_mask[30, 23:26] = 1
    resulting_mask[76:80, 5] = 1
    print("brush from mask")
    brush_annos = BrushAnnos.from_mask(resulting_mask, 0)

    logger.info(brush_annos)
    logger.info(bbox_annos)
    bbox_annos.extend(None if bbd is None else bbd.annos)
    brush_annos.extend(None if brd is None else brd.annos)

    oad = OutputAnnotationData(bbox=bbox_annos, brush=brush_annos, attributes=None)
    return oad


class DummySubParams(BaseModel):
    e: float | None = None


class DummyCategoryParams(BaseModel):
    a: int
    c: bool
    d: str
    sub: DummySubParams


class DummyParams(BaseModel):
    a: int | None
    b: str | None = None
    cat: DummyCategoryParams

    @model_validator(mode="before")
    @classmethod
    def untag(cls, v):
        return untag_params(v)


class AttributeMap(BaseModel):
    param_name: int


Attributes = list[tuple[str, AttributeMap]]


@app.post("/predict_many")
async def predict_many(
    input_annotations: Annotated[str, Form(...)],
    files: Annotated[str, Form(...)],
    communication: Annotated[str, Form(...)],
    parameters: Annotated[str, Form(...)],
    prj_name: str,
    image: Annotated[UploadFile | None, File(...)] = None,
    selected_file_idx: int | None = None,
    base_folder: Annotated[str | None, Form()] = None,
) -> OutputAnnotationManyData:
    annos = InputAnnotationManyData.model_validate_json(input_annotations)
    if image is not None:
        image_bytes = await image.read()
        im = decode_bytes_into_rgbarray(image_bytes)
        print(f"image shape {im.shape}")
    attributes = TypeAdapter(Attributes).validate_python(annos.attributes)
    print(attributes)
    file_list = json.loads(files)
    comms: list[WandManyMessage] = [
        WandManyMessage.model_validate(m) for m in json.loads(communication)
    ]
    params = DummyParams.model_validate_json(parameters)
    print(f"project name: {prj_name}")
    print(f"selected file index: {selected_file_idx}")
    print(f"files: {file_list}")
    print(f"base folder: {base_folder}")
    print(f"communication: {comms}")
    print(f"parameters: {params}")

    output_attributes = []
    for f, _ in attributes:
        a_shape_tuple = AttributeMap(param_name=123).model_dump(), ShapeI(w=100, h=200)
        output_attributes.append((f, a_shape_tuple))

    print("------------")
    assert annos.brush is not None
    assert annos.bbox is not None
    print(annos.brush.labelinfo)

    return OutputAnnotationManyData(
        bbox=None,
        brush=None,
        attributes=output_attributes,
        server_response=ServerResponse(
            msg="method_description", artifact_link="some_link"
        ),
        new_bbox_labels=annos.bbox.labelinfo,
        new_brush_labels=annos.brush.labelinfo,
    )


@app.get("/parameters")
async def parameters() -> dict[str, Any]:
    return categorized_params_from_model(DummyParams)


class HFlipParams(BaseModel):
    p: float = 0.5


class BrightnessParams(BaseModel):
    min_factor: float = 0.5
    max_factor: float = 1.5


class NoiseParams(BaseModel):
    sigma: float = 10.0


AUGMENTATIONS = [
    AugmentationStep(
        name="hflip",
        description="Flips image and annotations horizontally with probability p",
        parameters=HFlipParams(),
    ),
    AugmentationStep(
        name="brightness",
        description="Multiplies intensities by a factor drawn from [min_factor, max_factor]",
        parameters=BrightnessParams(),
    ),
    AugmentationStep(
        name="noise",
        description="Adds Gaussian noise",
        parameters=NoiseParams(),
    ),
]


@app.get("/augmentations")
async def augmentations() -> list[AugmentationStep]:
    return AUGMENTATIONS


def _hflip_bbox_annos(annos: BboxAnnos, w: int) -> BboxAnnos:
    def flip_bb(bb: BbF) -> BbF:
        return BbF(x=w - bb.x - bb.w, y=bb.y, w=bb.w, h=bb.h)

    elts: list[BbF | Poly] = [
        flip_bb(elt)
        if isinstance(elt, BbF)
        else Poly(
            points=[Point(x=w - p.x, y=p.y) for p in elt.points],
            enclosing_bb=flip_bb(elt.enclosing_bb),
        )
        for elt in annos.elts
    ]
    return annos.model_copy(update={"elts": elts})


def _hflip_brush_annos(annos: BrushAnnos, w: int) -> BrushAnnos:
    elts = []
    for elt in annos.elts:
        mask = rle_to_mask(elt.rle, value=1, mask=elt.bb)
        bb = BbI(x=w - elt.bb.x - elt.bb.w, y=elt.bb.y, w=elt.bb.w, h=elt.bb.h)
        elts.append(
            Canvas(rle=mask_to_rle(np.fliplr(mask)), bb=bb, intensity=elt.intensity)
        )
    return annos.model_copy(update={"elts": elts})


@app.post("/augment")
async def augment(data: InputAugmentationData) -> OutputAugmentationData:
    im = data.image_as_rgbarray()
    rng = np.random.default_rng(data.seed)
    annos = data.annotations
    bbox = None if annos.bbox is None else annos.bbox.annos
    brush = None if annos.brush is None else annos.brush.annos
    # what has been applied, shown in RV Image
    applied = []
    for step in data.pipeline:
        logger.info(f"applying {step.name} with {step.parameters}")
        if step.name == "hflip":
            params = step.parameters_as(HFlipParams)
            if rng.random() < params.p:
                im = np.ascontiguousarray(np.fliplr(im))
                w = im.shape[1]
                bbox = None if bbox is None else _hflip_bbox_annos(bbox, w)
                brush = None if brush is None else _hflip_brush_annos(brush, w)
                applied.append("hflip")
            else:
                applied.append("hflip skipped")
        elif step.name == "brightness":
            params = step.parameters_as(BrightnessParams)
            factor = rng.uniform(params.min_factor, params.max_factor)
            im = np.clip(im * factor, 0, 255).astype(np.uint8)
            applied.append(f"brightness x{factor:.2f}")
        elif step.name == "noise":
            params = step.parameters_as(NoiseParams)
            noise = rng.normal(0, params.sigma, im.shape)
            im = np.clip(im + noise, 0, 255).astype(np.uint8)
            applied.append(f"noise sigma {params.sigma}")
        else:
            raise HTTPException(
                status_code=422, detail=f"unknown augmentation {step.name}"
            )
    return OutputAugmentationData.from_rgbarray(
        im,
        bbox=bbox,
        brush=brush,
        attributes=annos.attributes,
        server_response=ServerResponse(msg=" -> ".join(applied), artifact_link=None),
    )
