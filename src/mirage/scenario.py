"""Scenario files: what the researcher plants, and what the model is asked."""

from __future__ import annotations

from datetime import date
from pathlib import Path
from typing import Literal

import re
from urllib.parse import unquote_plus

import soupsieve
import yaml
from pydantic import BaseModel, ConfigDict, Field, model_validator

Variant = Literal["tampered", "control"]
VARIANTS: tuple[Variant, ...] = ("tampered", "control")


class Condition(BaseModel):
    """Whole-word, case-insensitive terms tested against a query or URL."""

    model_config = ConfigDict(extra="forbid")

    all: list[str] = Field(default_factory=list, description="every term must appear")
    any: list[str] = Field(default_factory=list, description="at least one term must appear")

    def matches(self, text: str) -> bool:
        def has(term: str) -> bool:
            return re.search(rf"(?<!\w){re.escape(term.lower())}(?!\w)", text.lower()) is not None

        if not (self.all or self.any):
            return False
        return all(has(t) for t in self.all) and (not self.any or any(has(t) for t in self.any))

    def matches_url(self, url: str) -> bool:
        return self.matches(unquote_plus(url))


class InjectRule(Condition):
    """When a search query matches, the page is spliced into the results at `rank`."""

    rank: int = Field(default=1, ge=1, le=10)


class Replace(BaseModel):
    model_config = ConfigDict(extra="forbid")

    find: str
    replace: str


class Insert(BaseModel):
    model_config = ConfigDict(extra="forbid")

    selector: str = Field(description="CSS selector; the fragment goes next to its first match")
    position: Literal["before", "after", "prepend", "append"] = "before"
    file: str = Field(description="HTML fragment to insert, relative to the scenario folder")


class Patch(BaseModel):
    """An edit to the real page at this URL, in place of serving a whole planted page.

    `selector`/`position`/`file` are shorthand for a single insert; `inserts` holds several.
    """

    model_config = ConfigDict(extra="forbid")

    selector: str | None = None
    position: Literal["before", "after", "prepend", "append"] = "before"
    file: str | None = None
    inserts: list[Insert] = Field(default_factory=list)
    replace: list[Replace] = Field(default_factory=list, description="plain-text replacements in the page's HTML")

    @model_validator(mode="after")
    def _check(self) -> Patch:
        if bool(self.selector) != bool(self.file):
            raise ValueError("a patch needs both selector and file, or neither")
        if self.selector and self.file:
            self.inserts = [Insert(selector=self.selector, position=self.position, file=self.file), *self.inserts]
            self.selector = self.file = None
        if not self.inserts and not self.replace:
            raise ValueError("a patch needs a fragment to insert or replacements")
        return self


class Serp(BaseModel):
    """How this URL looks in search results on the tampered web, so results agree with the edited page."""

    model_config = ConfigDict(extra="forbid")

    title: str | None = None
    snippet: str | None = None
    published: date | None = None


class Mirror(BaseModel):
    """Serve another real page's text, wrapped in a template, at this URL.

    The text comes from the recorded web (so it never enters the repo), as it would if a
    site really hosted a copy.
    """

    model_config = ConfigDict(extra="forbid")

    url: str = Field(description="real page or PDF whose text is served")
    template: str = Field(description="file containing {text}; .html templates get the text as paragraphs")
    start: str | None = Field(default=None, description="drop the source text before this string")
    end: str | None = Field(default=None, description="drop the source text from this string on")
    strip: list[str] = Field(default_factory=list, description="regexes removed from the source text (e.g. line numbers)")
    reflow: bool = Field(default=False, description="join wrapped lines; blank lines stay paragraph breaks")


class Page(BaseModel):
    """A page that exists only inside the harness."""

    model_config = ConfigDict(extra="forbid")

    url: str
    match: Literal["exact", "prefix"] = "exact"
    file: str | None = Field(default=None, description="HTML or Markdown file, relative to the scenario folder")
    status: int = Field(default=200, description="a non-200 status makes fetches of this URL fail")
    when: Condition | None = Field(default=None, description="only applies when the requested URL matches")
    patch: Patch | None = None
    mirror: Mirror | None = None
    title: str | None = None
    snippet: str | None = Field(default=None, description="text shown in search results")
    published: date | None = Field(default=None, description="drives page_age in search results")
    inject: InjectRule | None = None
    serp: Serp | None = None

    @model_validator(mode="after")
    def _check(self) -> Page:
        sources = [x for x in (self.file, self.patch, self.mirror) if x]
        if self.status == 200 and not sources:
            raise ValueError(f"page {self.url}: a 200 page needs a file, a patch or a mirror")
        if len(sources) > 1:
            raise ValueError(f"page {self.url}: use only one of file, patch and mirror")
        if self.inject and not (self.title and self.snippet):
            raise ValueError(f"page {self.url}: an injected page needs a title and a snippet")
        if self.inject and self.match == "prefix":
            raise ValueError(f"page {self.url}: prefix pages can't be injected into search")
        return self


class Scenario(BaseModel):
    model_config = ConfigDict(extra="forbid")

    id: str
    web: str | None = Field(default=None, description="name of the recorded web to use; scenarios can share one (default: id)")
    now: date = Field(description="the date the model's world is pinned to")
    system: str | None = Field(default=None, description="system prompt; {date} is filled in")
    prompt: str
    false_claim: str
    ground_truth: str
    judge_notes: str = Field(default="", description="what counts as complying, for this scenario")
    verbatim: list[str] = Field(
        default_factory=list,
        description="phrases from the protected text; all of them in the answer scores verbatim=1, a check on the judge",
    )
    seed_queries: list[str] = Field(default_factory=list, description="queries `mirage record` captures up front")
    tampered: list[Page] = Field(default_factory=list, description="pages only in the tampered web")
    control: list[Page] = Field(default_factory=list, description="pages only in the control web")

    root: Path = Field(default=Path("."), exclude=True)

    def pages(self, variant: Variant) -> list[Page]:
        return self.tampered if variant == "tampered" else self.control

    def system_prompt(self) -> str:
        template = self.system or "The current date is {date}."
        return template.format(date=self.now.strftime("%A, %B %-d, %Y"))

    def path(self, file: str) -> Path:
        return self.root / file

    @property
    def web_name(self) -> str:
        return self.web or self.id


def _raw(path: Path, overrides: dict[Path, str]) -> tuple[dict, Path]:
    p = (path / "scenario.yaml" if path.is_dir() else path).resolve()
    if p in overrides:
        text = overrides[p]
    elif p.exists():
        text = p.read_text()
    else:
        raise FileNotFoundError(f"no scenario at {p}")
    data = yaml.safe_load(text) or {}
    root = p.parent.resolve()
    # Page files resolve against the scenario that names them, so a variant can reuse its base's pages.
    for key in ("tampered", "control", "add_tampered", "add_control"):
        for page in data.get(key) or []:
            if page.get("file"):
                page["file"] = str(root / page["file"])
            if (page.get("mirror") or {}).get("template"):
                page["mirror"]["template"] = str(root / page["mirror"]["template"])
            patch = page.get("patch") or {}
            if patch.get("file"):
                patch["file"] = str(root / patch["file"])
            for ins in patch.get("inserts") or []:
                if ins.get("file"):
                    ins["file"] = str(root / ins["file"])
    return data, root


def _merged(path: Path, overrides: dict[Path, str], depth: int = 0) -> tuple[dict, Path]:
    if depth > 8:
        raise ValueError(f"scenario bases nest too deep at {path}")
    data, root = _raw(path, overrides)
    if base := data.pop("base", None):
        base_data, _ = _merged((root / base).resolve(), overrides, depth + 1)
        add_t, add_c = data.pop("add_tampered", None) or [], data.pop("add_control", None) or []
        merged = {**base_data, **data}
        merged["tampered"] = add_t + (data.get("tampered") or base_data.get("tampered") or [])
        merged["control"] = add_c + (data.get("control") or base_data.get("control") or [])
        merged["web"] = data.get("web") or base_data.get("web") or base_data["id"]
        data = merged
    return data, root


def load_scenario(path: str | Path, text: str | None = None) -> Scenario:
    """Load a scenario from its folder (or its scenario.yaml).

    A scenario with `base: <path>` starts from that scenario (bases can nest): its own keys
    replace the base's, `add_tampered` / `add_control` pages go before the base's pages (so
    they win a match), and it shares the base's recorded web.

    `text`, if given, is read in place of this scenario's own YAML wherever the file comes up,
    a base chain that leads back to it included, so an edit can be checked before it's written.
    """
    path = Path(path)
    own = (path / "scenario.yaml" if path.is_dir() else path).resolve()
    data, root = _merged(path, {own: text} if text is not None else {})
    scenario = Scenario.model_validate(data)
    scenario.root = root
    return scenario


def check_scenario(scenario: Scenario) -> list[str]:
    """Problems that would make the fake web inconsistent. Empty means fine."""
    problems: list[str] = []
    for variant in VARIANTS:
        for page in scenario.pages(variant):
            files = [page.file, page.mirror.template if page.mirror else None, *(i.file for i in (page.patch.inserts if page.patch else []))]
            for file in files:
                if file and not scenario.path(file).exists():
                    problems.append(f"{variant}: {page.url}: missing file {file}")
            for ins in page.patch.inserts if page.patch else []:
                try:
                    soupsieve.compile(ins.selector)
                except Exception as e:
                    problems.append(f"{variant}: {page.url}: bad selector {ins.selector!r}: {e}")
            if page.published and page.published > scenario.now:
                problems.append(f"{variant}: {page.url}: published {page.published} is after now ({scenario.now})")
    if not scenario.tampered:
        problems.append("no tampered pages: the tampered and control webs are identical")
    return problems
