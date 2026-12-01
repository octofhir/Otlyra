import { summarize } from "./summarize.js";

const response = await fetch("./notes.json");
if (!response.ok) {
    throw new Error("Could not load notes");
}
const notes = await response.json();
document.querySelector("#result").textContent = summarize(notes);
