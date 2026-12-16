// name: fingers
// about: Shows how many fingers you hold up
// needs: camera

// Counts raised fingers on up to two hands and shows the number.
export default async function (od) {
  let shown = -1;
  od.status("Starting the camera");
  od.watch.hands(
    (hands) => {
      if (hands.fingers === shown) return;
      shown = hands.fingers;
      od.show(String(shown));
      od.status(hands.count === 0 ? "No hand in view" : hands.count + (hands.count === 1 ? " hand" : " hands"));
    },
    { fps: 8, max: 2 },
  );
}
