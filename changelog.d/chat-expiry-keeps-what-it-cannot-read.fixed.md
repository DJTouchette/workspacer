- A chat no longer expires while one of its files cannot be read or the saved
  chat is known to lack something. It is looked at again later.
- A Claude chat that comes back from a backup goes on after its last `/clear`,
  not before it. Backups made before this do not say where that was.
