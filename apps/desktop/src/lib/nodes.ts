// SPDX-License-Identifier: GPL-3.0-or-later

import type { NodeInfo, SubscriptionMeta } from "../api/client";
import { t } from "./i18n";
import { latencyUnit } from "./units";

export type DelayCell = number | "error" | "testing" | null;

/** Last successful node list, shared across Home and Nodes tab mounts. */
export type NodesSnapshot = {
  nodes: NodeInfo[];
  selectedTag: string;
  running: boolean;
};

type SnapshotListener = (snap: NodesSnapshot | undefined) => void;

let nodesSnapshot: NodesSnapshot | undefined;
let snapshotRevision = 0;
const snapshotListeners = new Set<SnapshotListener>();

export function readNodesSnapshot(): NodesSnapshot | undefined {
  return nodesSnapshot;
}

/** Monotonic selection revision; advances when the snapshot is cleared or
 * its selected tag changes. Content-only updates (favorites, group exits,
 * running state) notify subscribers without bumping it, so Home
 * does not mistake them for a node switch. */
export function nodesSnapshotRevision(): number {
  return snapshotRevision;
}

export function subscribeNodesSnapshot(listener: SnapshotListener): () => void {
  snapshotListeners.add(listener);
  return () => {
    snapshotListeners.delete(listener);
  };
}

function notifySnapshot(): void {
  const snap = nodesSnapshot;
  for (const listener of snapshotListeners) listener(snap);
}

function snapshotsEqual(
  left: NodesSnapshot | undefined,
  right: NodesSnapshot,
): boolean {
  return (
    left != null &&
    left.selectedTag === right.selectedTag &&
    left.running === right.running &&
    nodesEqual(left.nodes, right.nodes)
  );
}

/** Drop strategy-group member lists. Tags and the live exit stay. */
export function withoutGroupMembers(nodes: NodeInfo[]): NodeInfo[] {
  let changed = false;
  const next = nodes.map((node) => {
    if (node.group_all == null) return node;
    changed = true;
    return { ...node, group_all: null };
  });
  return changed ? next : nodes;
}

/**
 * Publish the last node list. The snapshot keeps no member lists: it lives for
 * the whole session, and large selector/urltest groups can list thousands of
 * members. A Nodes page that mounts from it fetches the members on its first
 * refresh.
 */
export function writeNodesSnapshot(snapshot: NodesSnapshot): void {
  const next = { ...snapshot, nodes: withoutGroupMembers(snapshot.nodes) };
  if (snapshotsEqual(nodesSnapshot, next)) return;
  if (nodesSnapshot === undefined || nodesSnapshot.selectedTag !== next.selectedTag) {
    snapshotRevision += 1;
  }
  nodesSnapshot = next;
  notifySnapshot();
}

export function clearNodesSnapshot(): void {
  snapshotRevision += 1;
  nodesSnapshot = undefined;
  notifySnapshot();
}

function nodeEqual(left: NodeInfo, right: NodeInfo): boolean {
  if (left === right) return true;
  if (
    left.tag !== right.tag ||
    left.outbound_type !== right.outbound_type ||
    left.group_now !== right.group_now
  ) {
    return false;
  }
  if (isFavoriteNode(left) !== isFavoriteNode(right)) return false;
  if (
    isFavoriteNode(left) &&
    (left.favorite_rank ?? null) !== (right.favorite_rank ?? null)
  ) {
    return false;
  }
  const leftMembers = left.group_all;
  const rightMembers = right.group_all;
  if (leftMembers === rightMembers) return true;
  if (!leftMembers || !rightMembers) return false;
  return sameMembers(leftMembers, rightMembers);
}

export function nodesEqual(a: NodeInfo[], b: NodeInfo[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (!nodeEqual(a[i], b[i])) return false;
  }
  return true;
}

function sameMembers(left: string[], right: string[]): boolean {
  if (left === right) return true;
  if (left.length !== right.length) return false;
  for (let i = 0; i < left.length; i++) {
    if (left[i] !== right[i]) return false;
  }
  return true;
}

/**
 * Revision of the active subscription: its id plus `last_updated`, which every
 * successful refresh (manual or automatic) moves, including one the provider
 * answered with "not modified". `null` when none is active. A change means the
 * node delay results no longer apply; that a no-change refresh also counts is
 * intended.
 */
export function activeSubscriptionRevision(
  subscriptions: Pick<SubscriptionMeta, "id" | "active" | "last_updated">[],
): string | null {
  const active = subscriptions.find((s) => s.active);
  return active ? `${active.id}@${active.last_updated ?? ""}` : null;
}

/**
 * Whether two lists describe the same set of outbounds: the same tags with the
 * same types, and every strategy group with the same members. Order and live
 * state (group exits, favorites) are ignored, and a group whose members are
 * unknown on either side (`group_all` null) matches. A different lineup means
 * another subscription or config, so a tag may now name another server.
 */
export function sameNodeLineup(a: NodeInfo[], b: NodeInfo[]): boolean {
  if (a === b) return true;
  if (a.length !== b.length) return false;
  const byTag = new Map<string, NodeInfo>();
  for (const node of a) byTag.set(node.tag, node);
  if (byTag.size !== a.length) return false;
  for (const node of b) {
    const old = byTag.get(node.tag);
    if (old === undefined || old.outbound_type !== node.outbound_type) return false;
    if (
      old.group_all != null &&
      node.group_all != null &&
      !sameMembers(old.group_all, node.group_all)
    ) {
      return false;
    }
  }
  return true;
}

/**
 * Merge a fresh node list into the previous one, keeping the previous object
 * for every unchanged node (matched by tag). Memoized rows then skip the
 * re-render a poll or tab reactivation would otherwise cause. Returns `prev`
 * itself when nothing changed.
 */
export function reuseUnchangedNodes(prev: NodeInfo[], next: NodeInfo[]): NodeInfo[] {
  if (prev === next) return prev;
  const byTag = new Map<string, NodeInfo>();
  for (const node of prev) byTag.set(node.tag, node);
  let same = prev.length === next.length;
  const merged = next.map((node, index) => {
    const old = byTag.get(node.tag);
    const kept = old !== undefined && nodeEqual(old, node) ? old : node;
    if (same && kept !== prev[index]) same = false;
    return kept;
  });
  return same ? prev : merged;
}

/** Favorites are optional: a missing flag with a rank still counts. */
export function isFavoriteNode(node: NodeInfo): boolean {
  return node.favorite === true || node.favorite_rank != null;
}

function favoriteRank(node: NodeInfo): number {
  return node.favorite_rank ?? Number.MAX_SAFE_INTEGER;
}

/**
 * Favorites first, newest first, then the provider order for everything else.
 * Returns the original array when nothing is favorited.
 */
export function orderNodesByFavorite(nodes: NodeInfo[]): NodeInfo[] {
  if (!nodes.some(isFavoriteNode)) return nodes;
  return nodes
    .map((node, index) => ({ node, index }))
    .sort((left, right) => {
      const leftFavorite = isFavoriteNode(left.node);
      const rightFavorite = isFavoriteNode(right.node);
      if (leftFavorite !== rightFavorite) return leftFavorite ? -1 : 1;
      if (!leftFavorite) return left.index - right.index;
      const rankDelta = favoriteRank(left.node) - favoriteRank(right.node);
      return rankDelta !== 0 ? rankDelta : left.index - right.index;
    })
    .map((entry) => entry.node);
}

/**
 * Optimistic favorite toggle. Favoriting puts the tag at rank 0 and shifts
 * the other favorites down; unfavoriting closes the rank gap. New node
 * objects are returned for changed rows, never mutated in place.
 */
export function applyFavoriteToNodes(
  nodes: NodeInfo[],
  tag: string,
  favorite: boolean,
): NodeInfo[] {
  if (!nodes.some((node) => node.tag === tag)) return nodes;

  const ordered = orderNodesByFavorite(nodes)
    .filter((node) => isFavoriteNode(node) && node.tag !== tag)
    .map((node) => node.tag);
  const nextFavorites = favorite ? [tag, ...ordered] : ordered;
  const ranks = new Map(nextFavorites.map((candidate, index) => [candidate, index]));
  let changed = false;
  const next = nodes.map((node) => {
    const rank = ranks.get(node.tag);
    if (node.tag === tag) {
      if (favorite) {
        const nextRank = rank ?? 0;
        if (node.favorite === true && node.favorite_rank === nextRank) return node;
        changed = true;
        return { ...node, favorite: true, favorite_rank: nextRank };
      }
      if (node.favorite !== true && node.favorite_rank == null) return node;
      changed = true;
      return { ...node, favorite: false, favorite_rank: null };
    }
    if (rank === undefined) return node;
    if (node.favorite === true && node.favorite_rank === rank) return node;
    changed = true;
    return { ...node, favorite: true, favorite_rank: rank };
  });
  return changed ? next : nodes;
}

export const STRATEGY_GROUP_TYPES = [
  "selector",
  "urltest",
  "fallback",
  "loadbalance",
] as const;

export function isGroupType(outboundType: string): boolean {
  return (STRATEGY_GROUP_TYPES as readonly string[]).includes(outboundType);
}

/** Whether the list comes from a profile with strategy groups. Flat profiles
 * (no groups) list their nodes under the injected `proxy` selector instead. */
export function hasStrategyGroups(nodes: readonly NodeInfo[]): boolean {
  return nodes.some((node) => isGroupType(node.outbound_type));
}

/**
 * Top-level rows in the profile's own structure.
 *
 * Flat profiles list every node, favorites first. Grouped profiles list their
 * strategy groups in profile order, then the nodes no group contains
 * (favorites first): a node inside a group shows up only among that group's
 * members. While any group's members are unknown (the shared snapshot drops
 * them), standalone nodes cannot be told apart from members and are left out
 * until the members arrive.
 */
export function structuredTopLevel(nodes: NodeInfo[]): NodeInfo[] {
  if (!hasStrategyGroups(nodes)) return orderNodesByFavorite(nodes);
  const groups = nodes.filter((node) => isGroupType(node.outbound_type));
  if (groups.some((group) => group.group_all == null)) return groups;
  const members = new Set<string>();
  for (const group of groups) {
    for (const member of group.group_all ?? []) members.add(member);
  }
  const standalone = nodes.filter(
    (node) => !isGroupType(node.outbound_type) && !members.has(node.tag),
  );
  return [...groups, ...orderNodesByFavorite(standalone)];
}

/**
 * A group's members with favorites first (newest first), provider order for
 * the rest. Returns `members` itself when no member is favorited.
 */
export function orderMembersByFavorite(
  members: string[],
  byTag: ReadonlyMap<string, NodeInfo>,
): string[] {
  const favorite = (tag: string) => {
    const node = byTag.get(tag);
    return node !== undefined && isFavoriteNode(node);
  };
  if (!members.some(favorite)) return members;
  return members
    .map((tag, index) => ({ tag, index }))
    .sort((left, right) => {
      const leftFavorite = favorite(left.tag);
      const rightFavorite = favorite(right.tag);
      if (leftFavorite !== rightFavorite) return leftFavorite ? -1 : 1;
      if (!leftFavorite) return left.index - right.index;
      const leftNode = byTag.get(left.tag);
      const rightNode = byTag.get(right.tag);
      const rankDelta =
        (leftNode ? favoriteRank(leftNode) : Number.MAX_SAFE_INTEGER) -
        (rightNode ? favoriteRank(rightNode) : Number.MAX_SAFE_INTEGER);
      return rankDelta !== 0 ? rankDelta : left.index - right.index;
    })
    .map((entry) => entry.tag);
}

const EXPANDED_GROUPS_STORAGE_KEY = "ice-box.nodes.expanded-groups";
/** Lineups whose expanded groups are remembered; older ones are dropped. */
const EXPANDED_GROUPS_MAX_LINEUPS = 8;

type ExpandedGroupsEntry = { lineup: string; groups: string[] };

/**
 * Key that tells subscriptions apart for the remembered expanded groups: the
 * sorted strategy-group tags. Empty for flat profiles, which have no groups.
 */
export function groupLineupKey(nodes: readonly NodeInfo[]): string {
  const tags = nodes
    .filter((node) => isGroupType(node.outbound_type))
    .map((node) => node.tag)
    .sort();
  return tags.length === 0 ? "" : JSON.stringify(tags);
}

function readExpandedGroupsEntries(): ExpandedGroupsEntry[] {
  try {
    const raw = window.localStorage.getItem(EXPANDED_GROUPS_STORAGE_KEY);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed.filter(
      (entry): entry is ExpandedGroupsEntry =>
        typeof entry === "object" &&
        entry !== null &&
        typeof entry.lineup === "string" &&
        Array.isArray(entry.groups) &&
        entry.groups.every((group: unknown) => typeof group === "string"),
    );
  } catch {
    return [];
  }
}

/** Groups the viewer left expanded for this lineup; empty (all collapsed)
 * when nothing is stored or storage is unavailable. */
export function readExpandedGroups(lineup: string): Set<string> {
  if (!lineup) return new Set();
  const entry = readExpandedGroupsEntries().find((item) => item.lineup === lineup);
  return new Set(entry?.groups ?? []);
}

/** Remember the expanded groups of this lineup, most recent lineup first. */
export function writeExpandedGroups(
  lineup: string,
  groups: ReadonlySet<string>,
): void {
  if (!lineup) return;
  const others = readExpandedGroupsEntries().filter((item) => item.lineup !== lineup);
  const next = [{ lineup, groups: [...groups] }, ...others].slice(
    0,
    EXPANDED_GROUPS_MAX_LINEUPS,
  );
  try {
    window.localStorage.setItem(EXPANDED_GROUPS_STORAGE_KEY, JSON.stringify(next));
  } catch {
    // Storage is a convenience only: the page works without it.
  }
}

/** Nesting depth followed when resolving a group's exit; also stops a cycle. */
const MAX_EXIT_DEPTH = 8;

/**
 * The node traffic through `tag` actually leaves by: a node is itself, a
 * strategy group follows its current exit (through nested groups) to a node.
 * A group without a known exit resolves to itself.
 */
export function resolveExitTag(
  tag: string,
  byTag: ReadonlyMap<string, NodeInfo>,
): string {
  let current = tag;
  for (let depth = 0; depth < MAX_EXIT_DEPTH; depth += 1) {
    const node = byTag.get(current);
    if (!node || !isGroupType(node.outbound_type) || !node.group_now) break;
    current = node.group_now;
  }
  return current;
}

/** Mark matching selector members as the live exit after a leaf pick. */
export function applySelectedTagToNodes(
  nodes: NodeInfo[],
  tag: string,
): NodeInfo[] {
  let changed = false;
  const next = nodes.map((n) => {
    if (!isGroupType(n.outbound_type)) return n;
    if (!n.group_all?.includes(tag) || n.group_now === tag) return n;
    changed = true;
    return { ...n, group_now: tag };
  });
  return changed ? next : nodes;
}

/** Update one strategy group's live exit after a member pick. */
export function applyGroupNowToNodes(
  nodes: NodeInfo[],
  group: string,
  member: string,
): NodeInfo[] {
  let changed = false;
  const next = nodes.map((n) => {
    if (n.tag !== group || n.group_now === member) return n;
    changed = true;
    return { ...n, group_now: member };
  });
  return changed ? next : nodes;
}

/** Delay cell text; an untested node (`null`) shows nothing. */
export function formatDelay(v: DelayCell): string {
  if (v === null) return "";
  if (v === "testing") return "…";
  if (v === "error") return t("delay.failed");
  return `${v} ${latencyUnit()}`;
}

export type DelayResultTone = "ok" | "warn" | "bad";

/** Color band for a numeric delay: <300 green, 300–999 yellow, ≥1000 red. */
export function delayResultTone(ms: number): DelayResultTone {
  if (ms < 300) return "ok";
  if (ms < 1000) return "warn";
  return "bad";
}

/** One block of the node grid as drawn: a strategy group's header with its
 * members, or a section of plain nodes. */
export type DelayTestSection = {
  /** The strategy group this section shows; null for plain nodes. */
  group: { group_now?: string | null } | null;
  /** Whether the group is folded: only its header, and so only its exit, is
   * on screen. */
  collapsed: boolean;
  /** Card tags in display order (favorites first). */
  cards: readonly string[];
};

/**
 * Leaf outbound tags to probe for a delay test, in the order the sections and
 * their cards appear on screen: a folded group contributes only its current
 * exit, an expanded one every card as displayed, so a favorited member is
 * probed before the rest of its group. A tag reached twice is probed once, at
 * its first position.
 */
export function delayTestTagsForSections(
  sections: readonly DelayTestSection[],
): string[] {
  const seen = new Set<string>();
  const tags: string[] = [];
  const push = (tag: string | null | undefined) => {
    if (!tag || seen.has(tag)) return;
    seen.add(tag);
    tags.push(tag);
  };
  for (const section of sections) {
    if (section.group && section.collapsed) {
      push(section.group.group_now);
      continue;
    }
    for (const tag of section.cards) push(tag);
  }
  return tags;
}

export function resolveSelectedTag(
  settingsTag: string | null | undefined,
  nodes: { tag: string }[],
): string {
  if (settingsTag && nodes.some((n) => n.tag === settingsTag)) {
    return settingsTag;
  }
  return nodes[0]?.tag ?? "";
}
