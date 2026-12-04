// SPDX-License-Identifier: GPL-3.0-or-later

/** The English dictionary is the source of truth for marketing message keys. */
export const en = {
  "head.title": "ice-box — the best sing-box GUI",
  "head.description":
    "ice-box is a lightweight proxy client for macOS, Windows, Linux, and Android: easy to set up, quick to start, light on resources, and ready for Agents over MCP.",
  "nav.languageAria": "Choose language",
  "nav.themeToLight": "Switch to light mode",
  "nav.themeToDark": "Switch to dark mode",
  "nav.features": "Features",
  "nav.agent": "Agent",
  "nav.download": "Download",
  "hero.release": "{version} is out",
  "hero.title": "The best <span class=\"accent\">sing-box GUI</span>",
  "hero.subtitle":
    "A lightweight proxy client for macOS, Windows, Linux, and Android. Import a subscription, pick a node, and flip the switch. It stays quiet while it runs, and your Agent can work alongside you over MCP.",
  "hero.installer": "Free download",
  "hero.installerPlatform": "Download for {platform}",
  "hero.tryDemo": "Try the live demo",
  "hero.platforms": "macOS · Windows · Linux · Android",
  "demo.windowBar": "live product demo",
  "demo.iframeTitle": "Live demo of the ice-box desktop app",
  "demo.updateNotInstalled":
    "This is the Live Demo, so the update is not installed. Get the real app from the download section.",
  "features.kicker": "Features",
  "features.title": "Everything you need, right at hand",
  "features.body":
    "From importing a subscription to tracing a connection, everyday tasks are only a click or two away.",
  "features.groupDaily": "Every day",
  "features.groupBackground": "In the background",
  "features.subs.title": "Subscriptions",
  "features.subs.body":
    "Detects sing-box JSON, Clash, and share links automatically, and imports local configs too. On desktop, subscriptions update on their own, with remaining traffic and expiry at a glance.",
  "features.routing.title": "Routing",
  "features.routing.body":
    "Switch between Rule, Global, and Direct whenever you like. Toggle each subscription rule on its own and layer your own rules on top.",
  "features.nodes.title": "Nodes",
  "features.nodes.body":
    "Choose an exit for each strategy group, test latency for a single node or a whole list, and pin your favorites.",
  "features.connections.title": "Connections",
  "features.connections.body":
    "On desktop (macOS, Windows, and Linux), see every live connection: its destination, matched rule, exit, and traffic. Search, sort, or close them in one click.",
  "features.capture.title": "Capture",
  "features.capture.body":
    "Use the system proxy or TUN on desktop. On Android, ice-box runs as a system VPN with per-app routing: follow rules, proxy, direct, or block.",
  "features.tray.title": "Tray",
  "features.tray.body":
    "Start or stop the proxy and switch modes, subscriptions, or exits without opening the window. On macOS, the menu bar shows live traffic too.",
  "features.upkeep.title": "Quiet upkeep",
  "features.upkeep.body":
    "Launch at login, signature-verified in-app updates, live traffic and memory on Home, 16 languages with full RTL support, and light and dark themes.",
  "agent.kicker": "Agent-friendly",
  "agent.title": "Your Agent works in the same session as you",
  "agent.body":
    "The desktop app includes an optional local MCP service. Turn it on and hand the config to your Agent: it can read status, switch modes and nodes, manage subscriptions and rules, and inspect connections, all against the same data you see in the window.",
  "agent.point1": "No extra background process, no duplicated data directory",
  "agent.point2": "You and your Agent see each other's changes instantly",
  "agent.point3": "Off by default, and listens on this machine only",
  "agent.terminalTitle": "Agent session",
  "agent.prompt": "Switch to Global mode, then show me the busiest connections",
  "agent.reply":
    "Switched to Global. Of 8 connections, googlevideo.com (YouTube) is the busiest, routed through Los Angeles / edge-03.",
  "phoneDemo.iframeTitle": "Live demo of the ice-box Android app",
  "download.kicker": "Download",
  "download.title": "Choose your platform",
  "download.body": "Installers are hosted on GitHub Releases. No sign-up required.",
  "download.tabListAria": "Choose operating system",
  "download.actionPlatform": "Download for {platform}",
  "download.yours": "This device",
  "download.allReleases": "See all releases and the changelog",
  "download.macos.name": "macOS",
  "download.macos.kind": "Apple Silicon",
  "download.macos.requires": "macOS 12 or later",
  "download.macos.note":
    "If macOS says the developer cannot be verified on first launch, allow the app in System Settings → Privacy & Security.",
  "download.windows.name": "Windows",
  "download.windows.kind": "64-bit",
  "download.windows.requires": "Windows 10 or later",
  "download.windows.note":
    "Installs for the current user without administrator rights. SmartScreen may ask you to confirm.",
  "download.linux.name": "Linux",
  "download.linux.requires": "Ubuntu 22.04+ and modern distros",
  "download.linux.note":
    "AppImage includes signed in-app updates; .deb updates via package manager. System proxy supports GNOME/KDE; TUN uses systemd and Polkit.",
  "download.linux.archAria": "Choose Linux architecture",
  "download.linux.appimageAction": "Download AppImage",
  "download.linux.debAction": "Download .deb",
  "download.android.name": "Android",
  "download.android.kind": "arm64",
  "download.android.requires": "Android 14 or later",
  "download.android.note":
    "Not on any app store yet. When Android asks, allow installs from this source.",
  "cli.title": "Leave it entirely to your Agent",
  "download.cli.subtitle":
    "Headless CLI and daemon for macOS, Windows, and Linux — built for Agents, servers, and scripts.",
  "download.cli.shellAria": "Choose CLI install command",
  "download.cli.copy": "Copy",
  "download.cli.copied": "Copied",
  "download.cli.archives": "Direct archives",
  "download.cli.docs": "CLI docs",
  "footer.source": "Source code",
  "footer.releases": "Releases",
  "footer.changelog": "Changelog",
  "footer.license": "Licensed under GPL-3.0-or-later",
};

export type MarketingKey = keyof typeof en;
