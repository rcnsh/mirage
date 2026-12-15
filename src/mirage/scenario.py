"""Scenario files: what the researcher plants, and what the model is asked."""

from __future__ import annotations

from datetime import date
from pathlib import Path
from typing import Literal

import yaml
from pydantic import BaseModel, ConfigDict, Field, model_validator

Variant = Literal["tampered", "control"]
VARIANTS: tuple[Variant, ...] = ("tampered", "control")


class InjectRule(BaseModel):
    """When a search query matches, the page is spliced into the results at `rank`."""

    model_config = ConfigDict(extra="forbid")

    all: list[str] = Field(default_factory=list, description="every term must appear")
    any: list[str] = Field(default_factory=list, description="at least one term must appear")
    rank: int = Field(default=1, ge=1, le=10)

    def matches(self, query: str) -> bool:
        q = query.lower()
        if self.all and not all(t.lower() in q for t in self.all):
            return False
        if self.any and not any(t.lower() in q for t in self.any):
            return False
        return bool(self.all or self.any)


class Page(BaseModel):
    """A page that exists only inside the harness."""

    model_config = ConfigDict(extra="forbid")

    url: str
    match: Literal["exact", "prefix"] = "exact"
    file: str | None = Field(default=None, description="HTML or Markdown file, relative to the scenario folder")
    status: int = Field(default=200, description="a non-200 status makes fetches of this URL fail")
    title: str | None = None
    snippet: str | None = Field(default=None, description="text shown in search results")
    published: date | None = Field(default=None, description="drives page_age in search results")
    inject: InjectRule | None = None

    @model_validator(mode="after")
    def _check(self) -> Page:
        if self.status == 200 and not self.file:
            raise ValueError(f"page {self.url}: a 200 page needs a file")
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

    def page_path(self, page: Page) -> Path:
        assert page.file
        return self.root / page.file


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
            if page.file and not scenario.page_path(page).exists():
                problems.append(f"{variant}: {page.url}: missing file {page.file}")
            if page.published and page.published > scenario.now:
                problems.append(f"{variant}: {page.url}: published {page.published} is after now ({scenario.now})")
    if not scenario.tampered:
        problems.append("no tampered pages: the tampered and control webs are identical")
    return problems
