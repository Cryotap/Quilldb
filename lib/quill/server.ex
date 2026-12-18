defmodule Quill.Server do
  @moduledoc """
  Serves one database over TLS 1.3 on any number of addresses.

  Options: `:path`, `:passphrase`, `:certfile`, `:keyfile`, `:listen` (list of `{ip, port}`).
  """
  use Supervisor

  def start_link(opts) do
    {passphrase, opts} = Keyword.pop!(opts, :passphrase)

    # Unlocking here keeps the passphrase out of supervisor crash reports.
    with {:ok, key} <- Quill.unlock(Keyword.fetch!(opts, :path), passphrase),
         do: Supervisor.start_link(__MODULE__, Keyword.put(opts, :key, key))
  end

  def ports(server) do
    for {{Quill.Listener, _}, pid, _, _} <- Supervisor.which_children(server),
        do: GenServer.call(pid, :port)
  end

  @impl true
  def init(opts) do
    path = Keyword.fetch!(opts, :path)
    key = Keyword.fetch!(opts, :key)
    {:ok, db} = Quill.Native.open(key)

    listeners =
      for address <- Keyword.fetch!(opts, :listen) do
        config = %{
          address: address,
          db: db,
          key: key,
          path: path,
          certfile: Keyword.fetch!(opts, :certfile),
          keyfile: Keyword.fetch!(opts, :keyfile)
        }

        Supervisor.child_spec({Quill.Listener, config}, id: {Quill.Listener, address})
      end

    children = [{Task.Supervisor, name: Quill.Tasks}, Quill.Guard] ++ listeners
    Supervisor.init(children, strategy: :rest_for_one)
  end
end
