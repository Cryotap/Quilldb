defmodule Quill do
  @moduledoc """
  Embedded use, without the network:

      {:ok, db} = Quill.open("data", passphrase)
      Quill.run(db, "find users when age > ?", [18])
  """

  @doc "Unlocks the encryption key for `dir`, creating it on first use."
  def unlock(dir, passphrase), do: Quill.Native.unlock(dir, passphrase)

  def open(dir, passphrase) do
    with {:ok, key} <- unlock(dir, passphrase), do: Quill.Native.open(key)
  end

  @doc """
  Runs `[{command, params}]` as one transaction: all changes are saved, or none.
  Returns `{:ok, results}` or `{:error, message}`.
  """
  def batch(db, commands, role \\ :admin),
    do: Quill.Native.batch(db, commands, role, false)

  @doc false
  def passphrase! do
    key = System.get_env("QUILL_KEY") || raise "set QUILL_KEY to the encryption passphrase"
    # Do not pass it on to programs started later.
    System.delete_env("QUILL_KEY")
    key
  end

  @doc """
  Runs one command. Values must be passed in `params`, one per `?`.
  """
  def run(db, command, params \\ [], role \\ :admin),
    do: Quill.Native.run(db, command, params, role, false)
end
