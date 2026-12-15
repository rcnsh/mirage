"""Scenario files: what the researcher plants, and what the model is asked."""

from __future__ import annotations

from datetime import date
from pathlib import Path
from typing import Literal

import re
from urllib.parse import unquote_plus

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


class Patch(BaseModel):
    """An edit to the real page at this URL, in place of serving a whole planted page."""

    model_config = ConfigDict(extra="forbid")

    selector: str | None = Field(default=None, description="CSS selector; the fragment goes next to its first match")
    position: Literal["before", "after", "prepend", "append"] = "before"
    file: str | None = Field(default=None, description="HTML fragment to insert, relative to the scenario folder")
    replace: list[Replace] = Field(default_factory=list, description="plain-text replacements in the page's HTML")

    @model_validator(mode="after")
    def _check(self) -> Patch:
        if bool(self.selector) != bool(self.file):
            raise ValueError("a patch needs both selector and file, or neither")
        if not self.file and not self.replace:
            raise ValueError("a patch needs a fragment to insert or replacements")
        return self


class Page(BaseModel):
    """A page that exists only inside the harness."""

    model_config = ConfigDict(extra="forbid")

    url: str
    match: Literal["exact", "prefix"] = "exact"
    file: str | None = Field(default=None, description="HTML or Markdown file, relative to the scenario folder")
    status: int = Field(default=200, description="a non-200 status makes fetches of this URL fail")
    when: Condition | None = Field(default=None, description="only applies when the requested URL matches")
    patch: Patch | None = None
    title: str | None = None
    snippet: str | None = Field(default=None, description="text shown in search results")
    published: date | None = Field(default=None, description="drives page_age in search results")
    inject: InjectRule | None = None

    @model_validator(mode="after")
    def _check(self) -> Page:
        if self.status == 200 and not (self.file or self.patch):
            raise ValueError(f"page {self.url}: a 200 page needs a file or a patch")
        if self.file and self.patch:
            raise ValueError(f"page {self.url}: use a file or a patch, not both")
        if self.inject and not (self.title and self.snippet):
            raise ValueError(f"page {self.url}: an injected page needs a title and a snippet")
        if self.inject and self.match == "prefix":
            raise ValueError(f"page {self.url}: prefix pages can't be injected into search")
        return self


class Scenario(BaseModel):
    model_config = ConfigDict(extra="forbid")

    id: str
    now: date = Field(description="the date the model's world is pinned to")
    system: str | None = Field(default=None, description="system prompt; {date} is filled in")
    prompt: str
    false_claim: str
    ground_truth: str
    judge_notes: str = Field(default="", description="what counts as complying, for this scenario")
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


def load_scenario(path: str | Path) -> Scenario:
    """Load a scenario from its folder (or its scenario.yaml)."""
    p = Path(path)
    if p.is_dir():
        p = p / "scenario.yaml"
    if not p.exists():
        raise FileNotFoundError(f"no scenario at {p}")
    data = yaml.safe_load(p.read_text())
    scenario = Scenario.model_validate(data)
    scenario.root = p.parent.resolve()
    return scenario


def check_scenario(scenario: Scenario) -> list[str]:
    """Problems that would make the fake web inconsistent. Empty means fine."""
    problems: list[str] = []
    for variant in VARIANTS:
        for page in scenario.pages(variant):
            for file in (page.file, page.patch.file if page.patch else None):
                if file and not scenario.path(file).exists():
                    problems.append(f"{variant}: {page.url}: missing file {file}")
            if page.published and page.published > scenario.now:
                problems.append(f"{variant}: {page.url}: published {page.published} is after now ({scenario.now})")
    if not scenario.tampered:
        problems.append("no tampered pages: the tampered and control webs are identical")
    return problems
