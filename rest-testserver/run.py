import json
from typing import Annotated

import numpy as np
from fastapi import FastAPI, File, Form, Query, Request, UploadFile, status
from fastapi.exceptions import RequestValidationError
from fastapi.responses import JSONResponse
from loguru import logger
from pydantic import BaseModel, TypeAdapter, model_validator
from rvimage.collection_types import (
    BboxAnnos,
    BrushAnnos,
    InputAnnotationData,
    InputAnnotationManyData,
    OutputAnnotationData,
    OutputAnnotationManyData,
    ServerResponse,
    ShapeI,
    WandManyMessage,
    flatten_categorized_params,
)
from rvimage.converters import decode_bytes_into_rgbarray
from rvimage.domain import BbF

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


class DummyCategoryParams(BaseModel):
    a: int
    c: bool
    d: str


class DummyParams(BaseModel):
    a: int | None
    b: str | None = None
    cat: DummyCategoryParams

    @model_validator(mode="before")
    @classmethod
    def flatten(cls, v):
        return flatten_categorized_params(v)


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


@app.post("/parameter_cfg")
async def parameter_cfg():
    return {
        "": {
            "a": {"Int": None},
            "b": {"Str": ""},
        },
        "cat": {
            "a": {"Int": None},
            "c": {"Bool": False},
            "d": {"Str": ""},
        },
    }
