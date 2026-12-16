// name: focus
// about: Says "Do your work" when you look away from the screen or down at your phone
// needs: camera sound

// Watches the face a few times a second. When the person has looked away or down for a
// moment it says "Do your work", and says it again every few seconds until they are back.
export default async function (od) {
  const HOLD_MS = 1500; // how long a look away must last before it counts
  const AGAIN_MS = 6000; // never nag more often than this

  const face = od.watch.face();
  od.status("Starting the camera");

  od.when(
    () => face.state !== null && (face.state.away || face.state.down),
    { for: HOLD_MS, repeat: AGAIN_MS, gap: AGAIN_MS },
    () => {
      od.status(face.state.present ? "Looking away" : "Not at the screen");
      od.say("Do your work");
    },
    () => {
      od.stop();
      od.status("Watching. You are at the screen.");
    },
  );

  // The first status once the camera sees the person.
  od.when(
    () => face.state !== null && face.state.present && !face.state.away && !face.state.down,
    {},
    () => od.status("Watching. You are at the screen."),
  );
}
