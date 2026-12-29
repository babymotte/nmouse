/* @refresh reload */
import { A, Navigate, Route, Router, useLocation } from "@solidjs/router";
import { createEffect, Show, type ParentProps } from "solid-js";
import { render } from "solid-js/web";
import Channels from "./Channels";
import Devices from "./Devices";
import { Feedback } from "./feedback";
import "./index.css";
import "./App.css";
import Preferences from "./Preferences";
import Presets from "./Presets";
import Routing from "./Routing";
import { online, start, state } from "./state";
import { ThemeApplier } from "./theme";

function Status() {
  const text = () => {
    if (!online()) {
      return "Connecting to nmouse …";
    }
    const registry = state.registry;
    if (registry?.connected) {
      return `Registry ${registry.url?.replace(/^http:\/\//, "")}`;
    }
    return registry?.url ? "Registry not available" : "Looking for a registry …";
  };
  const ok = () => online() && state.registry?.connected === true;
  return (
    <span class="status" role="status" title={state.registry?.error ?? ""}>
      <span class="dot" classList={{ on: ok(), problem: !ok() }} />
      <span class="text">{text()}</span>
    </span>
  );
}

function App(props: ParentProps) {
  const location = useLocation();
  let pages!: HTMLElement;
  // on narrow screens, not all of them are visible
  createEffect(() => {
    const path = location.pathname;
    requestAnimationFrame(() =>
      [...pages.querySelectorAll("a")]
        .find((it) => path.startsWith(it.pathname))
        ?.scrollIntoView({ inline: "center", block: "nearest" }),
    );
  });
  const outdated = () => {
    if (!online()) {
      return "The connection to nmouse is lost. What you see may be outdated.";
    }
    if (state.registry?.url && !state.registry.connected) {
      return `The registry is not available. What you see may be outdated. ${state.registry.error ?? ""}`;
    }
    return null;
  };
  return (
    <>
      <header>
        <A href="/" class="brand">
          <img src="/icon.svg" alt="" />
          nmouse
        </A>
        <nav aria-label="Pages" ref={pages}>
          <A href="/routing">Routing</A>
          <A href="/inputs">Inputs</A>
          <A href="/outputs">Outputs</A>
          <A href="/presets">Presets</A>
          <A href="/devices">Devices</A>
          <A href="/preferences">Preferences</A>
        </nav>
        <Status />
      </header>
      {/* not before there was a connection */}
      <Show when={state.registry && outdated()}>
        {(text) => <p class="banner">{text()}</p>}
      </Show>
      <main>{props.children}</main>
    </>
  );
}

const root = document.getElementById("root");
if (!root) {
  throw new Error("There is no root element");
}

start();
render(
  () => (
    <>
      <ThemeApplier />
      <Router root={App}>
        <Route path="/routing" component={Routing} />
        <Route
          path="/inputs/:id?"
          component={() => <Channels direction="inputs" />}
        />
        <Route
          path="/outputs/:id?"
          component={() => <Channels direction="outputs" />}
        />
        <Route path="/presets" component={Presets} />
        <Route path="/devices/:id?" component={Devices} />
        <Route path="/preferences" component={Preferences} />
        <Route path="*" component={() => <Navigate href="/routing" />} />
      </Router>
      <Feedback />
    </>
  ),
  root,
);
