// name: phone
// about: Beeps and tells you to put the phone down when a phone is in view
// needs: camera sound

// Looks for a phone in the camera picture. When one has been in view for a second it plays
// a sound and says so, and again every ten seconds while the phone stays.
export default async function (od) {
  const objects = od.watch.objects({ labels: ["phone"], minScore: 0.4 });
  od.status("Starting the camera");

  od.when(
    () => objects.state !== null && objects.state.has("phone"),
    { for: 1000, repeat: 10000, gap: 10000 },
    () => {
      od.status("Phone in view");
      od.show("Put the phone down");
      od.play("chime");
      od.say("Put the phone down");
    },
    () => {
      od.status("No phone in view");
      od.show("");
    },
  );

  od.when(
    () => objects.state !== null && !objects.state.has("phone"),
    {},
    () => od.status("No phone in view"),
  );
}
