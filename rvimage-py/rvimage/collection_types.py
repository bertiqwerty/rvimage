from __future__ import annotations

import json
from collections.abc import Callable, Iterable, Sequence
from types import NoneType, UnionType
from typing import (
    TYPE_CHECKING,
    Any,
    Protocol,
    Self,
    TypeVar,
    Union,
    get_args,
    get_origin,
)

import numpy as np
from pydantic import (
    BaseModel,
    field_validator,
    model_serializer,
    model_validator,
)
from pydantic.fields import FieldInfo

from rvimage.converters import (
    extract_polys_from_mask,
    fill_bbs_on_mask,
    fill_polys_on_mask,
    mask_to_rle,
    rle_to_mask,
)
from rvimage.domain import BbF, BbI, Poly, find_ccs

if TYPE_CHECKING:
    import pandas as pd

B = TypeVar("B", BbI, BbF)
T = TypeVar("T")


def _inbox_inds(
    container_boxes: Sequence[BbF | BbI],
    keep_or_remove: Sequence[T],
    convert_to_box: Callable[[T], B],
):
    return [
        i
        for i, elt in enumerate(keep_or_remove)
        if any(convert_to_box(elt) in cb for cb in container_boxes)
    ]


def _outofbox_inds(
    container_boxes: Sequence[BbF | BbI],
    keep_or_remove: Sequence[T],
    convert_to_box: Callable[[T], B],
):
    return [
        i
        for i, elt in enumerate(keep_or_remove)
        if all(convert_to_box(elt) not in cb for cb in container_boxes)
    ]


class _AnnotationProtocol(Protocol):
    elts: list
    cat_idxs: list[int]
    selected_mask: list[bool]


def _keep_inds(obj: _AnnotationProtocol, inds: list[int]):
    obj.elts = [obj.elts[i] for i in inds]
    obj.cat_idxs = [obj.cat_idxs[i] for i in inds]
    obj.selected_mask = [obj.selected_mask[i] for i in inds]


class ShapeI(BaseModel):
    w: int
    h: int


class LabelInfo(BaseModel):
    new_label: str
    labels: list[str]
    colors: list[list[int]]
    cat_ids: list[int]
    cat_idx_current: int
    show_only_current: bool


def _bbox_elt_to_bb(elt: BbF | Poly) -> BbF:
    return elt if isinstance(elt, BbF) else elt.enclosing_bb


class BboxAnnos(BaseModel):
    elts: list[BbF | Poly]
    cat_idxs: list[int]
    selected_mask: list[bool]

    @model_validator(mode="before")
    @classmethod
    def resolve_bb_poly(
        cls, data: dict | list[tuple[str, dict]]
    ) -> dict | list[tuple[str, dict]]:
        # remove the type-info from the dict
        if isinstance(data, dict):
            if len(data["elts"]) > 0 and isinstance(data["elts"][0], dict):
                data["elts"] = [next(v for v in d.values()) for d in data["elts"]]
        else:
            for _, perimage_data in data:
                if len(perimage_data["elts"]) > 0 and isinstance(
                    perimage_data["elts"][0], dict
                ):
                    perimage_data["elts"] = [
                        next(v for v in d.values()) for d in perimage_data["elts"]
                    ]
        return data

    @model_validator(mode="after")
    def check_len(self) -> Self:
        assert len(self.elts) == len(self.cat_idxs) == len(self.selected_mask)
        return self

    @model_serializer()
    def serialize_model(self):
        elts = [
            {"BB": elt.model_dump()}
            if isinstance(elt, BbF)
            else {"Poly": elt.model_dump()}
            for elt in self.elts
        ]
        return {
            "cat_idxs": self.cat_idxs,
            "selected_mask": self.selected_mask,
            "elts": elts,
        }

    @classmethod
    def from_mask(cls, mask: np.ndarray, cat_idx: int) -> Self:
        """
        Create BboxAnnos from a binary mask.
        """
        polys = extract_polys_from_mask(mask, abs_coords_output=True)
        cat_idxs = [cat_idx] * len(polys)

        return cls(
            elts=[Poly.from_points(points) for points in polys],
            cat_idxs=cat_idxs,
            selected_mask=[False] * len(polys),
        )

    def extend(self, other: Self | None):
        """
        Extend the current BboxAnnos with another BboxAnnos.
        """
        if other is None:
            return self
        for o_elt, o_cat_idx, o_selected in zip(
            other.elts, other.cat_idxs, other.selected_mask
        ):
            self.append_elt(o_elt, o_cat_idx, o_selected)

    def append_elt(
        self, elt: BbI | BbF | Poly, cat_idx: int, selected_mask: bool = False
    ):
        if isinstance(elt, BbI):
            elt = BbF.from_bbi(elt)
        is_duplicate = any(
            elt.equals(elt_i) and cat_idx == cat_idx_i
            for elt_i, cat_idx_i in zip(self.elts, self.cat_idxs)
        )
        if not is_duplicate:
            self.elts.append(elt)
            self.cat_idxs.append(cat_idx)
            self.selected_mask.append(selected_mask)

    @classmethod
    def from_elt(cls, elt: BbI | BbF | Poly, cat_idx: int) -> Self:
        if isinstance(elt, BbI):
            elt = BbF.from_bbi(elt)
        return cls(elts=[elt], cat_idxs=[cat_idx], selected_mask=[False])

    def fill_mask(self, im_mask: np.ndarray, cat_idx: int, value: int = 1):
        fill_polys_on_mask(
            polygons=(
                elt.points
                for elt, cat_idx_ in zip(self.elts, self.cat_idxs)
                if cat_idx == cat_idx_ and isinstance(elt, Poly)
            ),
            value=value,
            im_mask=im_mask,
            abs_coords_input=True,
        )
        fill_bbs_on_mask(
            bbs=(
                elt
                for elt, cat_idx_ in zip(self.elts, self.cat_idxs)
                if cat_idx == cat_idx_ and isinstance(elt, BbF)
            ),
            value=value,
            im_mask=im_mask,
            abs_coords_input=True,
        )

    def bbs(self, cat_idx: list[int] | None = None) -> Iterable[BbF]:
        return (
            elt if isinstance(elt, BbF) else elt.enclosing_bb
            for elt, cat_idx_ in zip(self.elts, self.cat_idxs)
            if cat_idx is None or cat_idx_ in cat_idx
        )

    def keep_only_inbox_annos(self, bbs: Sequence[BbF | BbI]):
        """Keep all annotations whose bounding box is contained in one of the passed bbs"""
        inds = _inbox_inds(
            bbs,
            self.elts,
            _bbox_elt_to_bb,
        )
        _keep_inds(self, inds)

    def remove_inbox_annos(self, bbs: Sequence[BbF | BbI]):
        """Remove all annotations whose bounding box is contained in one of the passed bbs"""
        inds = _outofbox_inds(
            bbs,
            self.elts,
            lambda elt: elt if isinstance(elt, BbF) else elt.enclosing_bb,
        )
        _keep_inds(self, inds)

    def find_max_overlap_bb_with_zoombox(self, zb: BbI, cat_idxs: list[int]) -> BbI:
        if len(self.elts) > 0:
            max_ol_bb = zb.find_max_overlap_bb(self.bbs(cat_idxs))
            if max_ol_bb is None:
                return zb
            else:
                return max_ol_bb.to_bbi()
        else:
            return zb


class Canvas(BaseModel):
    rle: list[int]
    bb: BbI
    intensity: float


def _brush_elt_to_bb(elt: Canvas) -> BbI:
    return elt.bb


class BrushAnnos(BaseModel):
    elts: list[Canvas]
    cat_idxs: list[int]
    selected_mask: list[bool]

    @model_validator(mode="after")
    def check_len(self) -> Self:
        assert len(self.elts) == len(self.cat_idxs) == len(self.selected_mask)
        return self

    @classmethod
    def from_mask(cls, im_mask: np.ndarray, cat_idx: int) -> Self:
        """
        Create BrushAnnos from a binary mask.
        """
        ccs, _ = find_ccs(im_mask)
        rles = [mask_to_rle(cc.im) for cc in ccs]

        return cls(
            elts=[
                Canvas(rle=rle, bb=cc.bb, intensity=1.0) for rle, cc in zip(rles, ccs)
            ],
            cat_idxs=[cat_idx] * len(ccs),
            selected_mask=[False] * len(ccs),
        )

    def fill_mask(self, im_mask: np.ndarray, cat_idx: int, value: int = 1):
        """Create a binary mask from all brush annotations of the given category

        Args:
            im_mask: output mask to write on
            cat_idx: index of category to be written
            value: image intensity of masked pixels
        """
        for elt, cat_idx_ in zip(self.elts, self.cat_idxs):
            if cat_idx == cat_idx_:
                im_bb_mask = rle_to_mask(elt.rle, value=value, mask=elt.bb)
                im_mask[elt.bb.slices][im_bb_mask > 0] = im_bb_mask[im_bb_mask > 0]

    def extend(self, other: Self | None):
        """
        Extend the current BrushAnnos with another BrushAnnos.
        """
        if other is None:
            return self
        self.elts += other.elts
        self.cat_idxs += other.cat_idxs
        self.selected_mask += other.selected_mask

    def bbs(self, cat_idx: list[int] | None = None) -> Iterable[BbI]:
        return (
            _brush_elt_to_bb(elt)
            for elt, cat_idx_ in zip(self.elts, self.cat_idxs)
            if cat_idx is None or cat_idx_ in cat_idx
        )

    def keep_only_inbox_annos(self, bbs: Sequence[BbI | BbF]):
        """Keep all annotations whose bounding box is contained in of the passed bbs"""
        inds = _inbox_inds(bbs, self.elts, _brush_elt_to_bb)
        _keep_inds(self, inds)

    def remove_inbox_annos(self, bbs: Sequence[BbI | BbF]):
        """Keep all annotations whose bounding box is contained in of the passed bbs"""
        inds = _outofbox_inds(bbs, self.elts, _brush_elt_to_bb)
        _keep_inds(self, inds)


class InputBboxData(BaseModel):
    annos: BboxAnnos
    labelinfo: LabelInfo


class InputBrushData(BaseModel):
    annos: BrushAnnos
    labelinfo: LabelInfo


AttributeMap = dict[str, float | int | str | bool | None]


class InputAnnotationData(BaseModel):
    bbox: InputBboxData | None
    brush: InputBrushData | None
    attributes: AttributeMap | None

    @field_validator("attributes", mode="before")
    @classmethod
    def flatten_attributes(cls, data: AttributeMap):
        if data is not None:
            data = flatten_params(data)
        return data


class InputBboxManyData(BaseModel):
    annos: list[tuple[str, BboxAnnos]]
    labelinfo: LabelInfo


class InputBrushManyData(BaseModel):
    annos: list[tuple[str, BrushAnnos]]
    labelinfo: LabelInfo


Attributes = list[tuple[str, AttributeMap]]


class InputAnnotationManyData(BaseModel):
    bbox: InputBboxManyData | None
    brush: InputBrushManyData | None
    attributes: Attributes | None

    @field_validator("attributes", mode="before")
    @classmethod
    def flatten_attributes(cls, data: list[tuple[str, AttributeMap]]):
        if data is not None:
            data = flatten_list_of_params(data)
        return data


class OutputAnnotationData(BaseModel):
    bbox: BboxAnnos | None
    brush: BrushAnnos | None
    attributes: AttributeMap | None


class ServerResponse(BaseModel):
    msg: str
    artifact_link: str | None


class OutputAnnotationManyData(BaseModel):
    bbox: list[tuple[str, tuple[BboxAnnos, ShapeI]]] | None
    brush: list[tuple[str, tuple[BrushAnnos, ShapeI]]] | None
    attributes: list[tuple[str, tuple[AttributeMap, ShapeI]]] | None
    server_response: ServerResponse | None = None
    new_bbox_labels: LabelInfo | None = None
    new_brush_labels: LabelInfo | None = None


class WandManyMessage(BaseModel):
    comment: str
    response: str | None = None
    success_assessment: int | None = None


class StatsCmdInput(BaseModel):
    """Read by an annotation statistics command from stdin."""

    annotations: InputAnnotationManyData
    # annotation key to path of the image in RV Image's file cache
    images: dict[str, str] | None


StatsCell = str | int | float | bool | None


class StatsTable(BaseModel):
    """Written by an annotation statistics command to stdout, shown as table in RV Image."""

    columns: list[str]
    data: list[list[StatsCell]]
    # tooltips of the column headers
    column_hints: list[str | None] = []

    @model_validator(mode="after")
    def check_row_lengths(self) -> Self:
        for row in self.data:
            if len(row) != len(self.columns):
                raise ValueError(f"row {row} does not have {len(self.columns)} columns")
        return self

    @classmethod
    def from_dataframe(
        cls, df: pd.DataFrame, column_hints: list[str | None] | None = None
    ) -> StatsTable:
        """The index of `df` is dropped and missing values become None."""
        # to_json converts numpy scalars to native types and NaN to null
        split = json.loads(df.to_json(orient="split", index=False))
        return cls(
            columns=split["columns"],
            data=split["data"],
            column_hints=column_hints or [],
        )


def flatten_params(values: dict) -> dict:
    if isinstance(values, dict):
        for field_k, field_v in values.items():
            if isinstance(field_v, dict):
                values[field_k] = next(iter(field_v.values()))
    return values


def flatten_categorized_params(values: dict) -> dict:
    """Flattens the categorized parameters of wand-many predictions.

    RV Image sends `{"": {...}, "category": {...}}`. Uncategorized parameters under `""`
    end up at the top level and each category becomes a nested dict, e.g.,
    `{"": {"a": {"Int": 1}}, "cat": {"a": {"Bool": True}}}` becomes `{"a": 1, "cat": {"a": True}}`.
    """
    if not isinstance(values, dict):
        return values
    result = flatten_params(dict(values.get("", {})))
    for category, params in values.items():
        if category == "":
            continue
        if category in result:
            raise ValueError(
                f"category '{category}' has the same name as an uncategorized parameter"
            )
        result[category] = flatten_params(dict(params))
    return result


_PARAM_TYPE_TAGS: dict[type, str] = {
    bool: "Bool",
    int: "Int",
    float: "Float",
    str: "Str",
}
_EMPTY_PARAM_VALUES: dict[str, Any] = {
    "Bool": False,
    "Int": None,
    "Float": None,
    "Str": "",
}


def _without_none(annotation: Any) -> Any:
    if get_origin(annotation) in (Union, UnionType):
        args = [a for a in get_args(annotation) if a is not NoneType]
        if len(args) == 1:
            return args[0]
    return annotation


def _tagged_param(name: str, field: FieldInfo) -> dict[str, Any]:
    annotation = _without_none(field.annotation)
    tag = _PARAM_TYPE_TAGS.get(annotation)
    if tag is None:
        raise TypeError(
            f"parameter '{name}' has unsupported type {field.annotation}, "
            f"supported are {list(_PARAM_TYPE_TAGS)} and None"
        )
    default = (
        None if field.is_required() else field.get_default(call_default_factory=True)
    )
    return {tag: _EMPTY_PARAM_VALUES[tag] if default is None else default}


def categorized_params_from_model(
    model: type[BaseModel],
) -> dict[str, dict[str, dict[str, Any]]]:
    """Describes the parameters of a model as RV Image expects them from a wand-many server.

    The inverse of `flatten_categorized_params`. Fields of type bool, int, float, or str, each
    optionally with None, are uncategorized parameters. Fields whose type is a model are
    categories containing the fields of that model. Defaults of fields are used as values.
    For example, a model with `a: int | None` and `cat: Cat` where `Cat` has `b: bool = True`
    becomes `{"": {"a": {"Int": None}}, "cat": {"b": {"Bool": True}}}`.
    """
    uncategorized: dict[str, dict[str, Any]] = {}
    categories: dict[str, dict[str, dict[str, Any]]] = {}
    for name, field in model.model_fields.items():
        annotation = _without_none(field.annotation)
        if isinstance(annotation, type) and issubclass(annotation, BaseModel):
            categories[name] = {
                cat_name: _tagged_param(cat_name, cat_field)
                for cat_name, cat_field in annotation.model_fields.items()
            }
        else:
            uncategorized[name] = _tagged_param(name, field)
    return ({"": uncategorized} if uncategorized else {}) | categories


def flatten_list_of_params(
    values: list[tuple[str, dict]],
) -> list[tuple[str, dict]]:
    return [(k, flatten_params(v)) for k, v in values]
