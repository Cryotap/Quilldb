defmodule Mix.Tasks.Quill.Recovery do
  @shortdoc "Adds a recovery key: QUILL_KEY=passphrase mix quill.recovery"
  @moduledoc """
  Creates a random recovery key for `data/app.quill` and prints it once.
  Store it offline: it opens the database if the passphrase is lost.
  Stop the server first. Set `QUILL_KEY` to the current passphrase.
  """
  use Mix.Task

  @impl true
  def run(_) do
    key = System.get_env("QUILL_KEY") || Mix.raise("set QUILL_KEY to the current passphrase")

    case Quill.add_recovery_key("data/app.quill", key) do
      {:ok, recovery} -> Mix.shell().info("Recovery key (shown once, store it offline):\n" <> recovery)
      {:error, message} -> Mix.raise(message)
    end
  end
end
