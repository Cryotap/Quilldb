defmodule Mix.Tasks.Quill.Rekey do
  @shortdoc "Changes the encryption passphrase: QUILL_KEY=old QUILL_NEW_KEY=new mix quill.rekey"
  @moduledoc """
  Rewrites `data/app.quill` (and `data/app.quill.users`) under a new passphrase.
  Stop the server first and take a backup. Set `QUILL_KEY` to the current
  passphrase and `QUILL_NEW_KEY` to the new one (at least 16 characters).
  """
  use Mix.Task

  @impl true
  def run(_) do
    old = System.get_env("QUILL_KEY") || Mix.raise("set QUILL_KEY to the current passphrase")
    new = System.get_env("QUILL_NEW_KEY") || Mix.raise("set QUILL_NEW_KEY to the new passphrase")

    case Quill.rekey("data/app.quill", old, new) do
      :ok -> Mix.shell().info("passphrase changed")
      {:error, message} -> Mix.raise(message)
    end
  end
end
